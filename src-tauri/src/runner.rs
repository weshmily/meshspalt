//! 子进程执行：合并 stdout/stderr、按行回调、可取消（杀进程树）。
//!
//! 三条规矩（手册 11.2）：stdout 只当日志不解析语义、取消必须杀进程树、
//! 路径统一走绝对路径。

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Spec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub envs: Vec<(String, String)>,
    /// 多久没有输出就认为卡死（None = 不管）
    pub idle_timeout: Option<Duration>,
}

impl Spec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            envs: Vec::new(),
            idle_timeout: None,
        }
    }

    /// 长时间没输出就判卡死（引擎跑到一半挂住时不至于一直等）
    pub fn idle_timeout(mut self, d: Duration) -> Self {
        self.idle_timeout = Some(d);
        self
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, list: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(list.into_iter().map(|s| s.into()));
        self
    }

    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn env(mut self, k: &str, v: impl Into<String>) -> Self {
        self.envs.push((k.to_string(), v.into()));
        self
    }

    /// 失败时把完整命令行写进日志，方便复现
    #[allow(dead_code)]
    pub fn display(&self) -> String {
        let mut s = self.program.display().to_string();
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push('"');
                s.push_str(a);
                s.push('"');
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

pub struct Outcome {
    pub code: i32,
    pub cancelled: bool,
    /// 进程最后几十行输出：失败时没这个就只能看到一句"跑挂了"
    pub tail: Vec<String>,
    /// 被我们自己判定为"已经崩了"而提前收掉的进程（OOM / 卡死无输出）
    pub fatal: Option<String>,
}

const TAIL_LINES: usize = 60;
/// 崩了之后给多少秒让它把 traceback 吐完，再动手收尸
const FATAL_GRACE: Duration = Duration::from_secs(20);

/// 引擎崩溃的典型信号。命中就说明这轮已经废了——OOM 之后进程常常还挂着
/// 半小时不放内存（实测 Open3D TSDF 爆内存后攥着 30 GB 不退），必须自己收。
fn fatal_mark(line: &str) -> Option<String> {
    let l = line.to_ascii_lowercase();
    if l.contains("memoryerror") || l.contains("bad allocation") || l.contains("out of memory") {
        Some("引擎内存不足（OOM）".into())
    } else if l.contains("traceback (most recent call last)") {
        Some("引擎抛异常".into())
    } else {
        None
    }
}

/// 当前活着的引擎进程。app 退出 / 崩溃时按这张表兜底清场，别留孤儿吃内存
static LIVE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

fn live_add(pid: u32) {
    if let Ok(mut v) = LIVE.lock() {
        v.push(pid);
    }
}

fn live_del(pid: u32) {
    if let Ok(mut v) = LIVE.lock() {
        v.retain(|&p| p != pid);
    }
}

/// 杀掉所有还在跑的引擎进程（app 退出时调用）
pub fn kill_all_live() {
    let pids = match LIVE.lock() {
        Ok(mut v) => std::mem::take(&mut *v),
        Err(_) => return,
    };
    for pid in pids {
        kill_tree(pid);
    }
}

pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
}

/// 把一路输出按 \n 或 \r 切行（tqdm 用 \r 原地刷新）。
fn pump<R: Read>(mut reader: R, tx: Sender<String>) {
    let mut buf = [0u8; 8192];
    let mut acc: Vec<u8> = Vec::with_capacity(256);
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\n' || b == b'\r' {
                        if !acc.is_empty() {
                            let line = String::from_utf8_lossy(&acc).trim().to_string();
                            acc.clear();
                            if !line.is_empty() {
                                let _ = tx.send(line);
                            }
                        }
                    } else {
                        acc.push(b);
                    }
                }
            }
            Err(_) => break,
        }
    }
    if !acc.is_empty() {
        let line = String::from_utf8_lossy(&acc).trim().to_string();
        if !line.is_empty() {
            let _ = tx.send(line);
        }
    }
}

/// 跑一个进程直到退出。`on_line` 在调用线程里串行执行，可以放心更新状态。
pub fn run<F>(spec: &Spec, cancel: &Arc<AtomicBool>, mut on_line: F) -> Result<Outcome, String>
where
    F: FnMut(&str),
{
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
    }
    // 关掉控制台弹窗，也让 Qt/COLMAP 不去找交互终端
    cmd.env("PYTHONIOENCODING", "utf-8");
    // 2DGS 训练里会用 matplotlib 画深度图，强制无界面后端，别去碰 Tk
    cmd.env("MPLBACKEND", "Agg");
    for (k, v) in &spec.envs {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动失败：{}（{e}）", spec.program.display()))?;
    let pid = child.id();
    live_add(pid);

    let (tx, rx) = channel::<String>();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump(out, tx));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump(err, tx));
    }
    drop(tx);

    let mut cancelled = false;
    let mut tail: Vec<String> = Vec::new();
    let mut fatal: Option<(String, Instant)> = None;
    let mut killed = false;
    let mut last_line = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) && !cancelled {
            cancelled = true;
            killed = true;
            kill_tree(pid);
        }
        // 已经崩了（OOM / traceback）就给它 FATAL_GRACE 把话说完整，然后动手收尸；
        // 不收的话它会攥着几十 GB 内存挂在那儿，整个系统跟着遭殃
        if let Some((_, at)) = &fatal {
            if !killed && at.elapsed() >= FATAL_GRACE {
                killed = true;
                kill_tree(pid);
            }
        }
        if let Some(limit) = spec.idle_timeout {
            if !killed && last_line.elapsed() >= limit {
                killed = true;
                fatal = Some((
                    format!("引擎 {} 分钟没有任何输出，判定卡死", limit.as_secs() / 60),
                    Instant::now(),
                ));
                kill_tree(pid);
            }
        }
        match rx.recv_timeout(Duration::from_millis(120)) {
            Ok(line) => {
                last_line = Instant::now();
                if fatal.is_none() {
                    if let Some(mark) = fatal_mark(&line) {
                        fatal = Some((mark, Instant::now()));
                    }
                }
                if tail.len() == TAIL_LINES {
                    tail.remove(0);
                }
                tail.push(line.clone());
                on_line(&line)
            }
            Err(RecvTimeoutError::Timeout) => {
                if killed {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    live_del(pid);

    let status = child.wait().map_err(|e| format!("等待进程退出失败：{e}"))?;
    let code = status.code().unwrap_or(-1);

    // 取消时 taskkill 的退出码不可信，统一按"被取消"处理
    if cancelled {
        return Ok(Outcome {
            code,
            cancelled: true,
            tail,
            fatal: None,
        });
    }
    Ok(Outcome {
        code,
        cancelled: false,
        tail,
        fatal: fatal.map(|(m, _)| m),
    })
}

/// 常用的一段式调用：跑完拿输出（给 ffprobe 那种要读结果用）
#[allow(dead_code)]
pub fn capture(spec: &Spec) -> Result<String, String> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args).stdin(Stdio::null());
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in &spec.envs {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("执行失败：{}（{e}）", spec.program.display()))?;
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}
