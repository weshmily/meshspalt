import { defineConfig, type Plugin } from "vite";
import vue from "@vitejs/plugin-vue";
import { readFileSync } from "node:fs";
import { fileURLToPath, URL } from "node:url";

/**
 * SuperSplat 源码里的图标全部按 `import svg from './x.svg'` 引入，并依赖 rollup-plugin-image
 * 生成的 `data:image/svg+xml,<percent-encoded>` 格式（menu.ts 的 createSvg 会 decode 这段 URL）。
 * Vite 默认把 SVG 当静态资源返回 URL，这里用一个小插件还原上游的导入语义。
 */
function supersplatSvgDataUri(): Plugin {
  return {
    name: "supersplat-svg-data-uri",
    enforce: "pre",
    load(id) {
      const clean = id.split("?")[0];
      if (!clean.toLowerCase().endsWith(".svg")) return null;
      const svg = readFileSync(clean, "utf8").replace(/\r?\n/g, " ").trim();
      return `export default "data:image/svg+xml,${encodeURIComponent(svg)}";`;
    },
  };
}

/**
 * SuperSplat 上游 scss 里有大量通用类名（.panel / .toolbar / .menu / .popup ...），
 * 源码级集成到同一 document 后会污染宿主界面（比如宿主左侧 .panel 被套上 position:absolute）。
 * 编译完成后统一把 SuperSplat 自身（含 PCUI 主题）的每条规则限定到 #app-container 下。
 */
function scopeSuperSplatCss() {
  // SuperSplat 编辑器本体在 #app-container 内；合并进宿主顶栏的菜单 DOM 在 .ss-menu-host 内。
  // 两处都加上该作用域，既保留上游菜单样式，又不让通用类名（.panel/.menu/.toolbar）泄漏到宿主。
  const scope = ":is(#app-container, .ss-menu-host)";
  return {
    postcssPlugin: "scope-supersplat-css",
    Rule(rule: {
      selector: string;
      selectors: string[];
      source?: { input?: { file?: string; from?: string } };
      parent?: { type?: string; name?: string };
    }) {
      const file = (rule.source?.input?.file || rule.source?.input?.from || "").replace(/\\/g, "/");
      const isSuper = file.includes("/src/supersplat/") || file.includes("/@playcanvas/pcui/");
      if (!isSuper) return;
      if (rule.parent?.type === "atrule" && /keyframes$/i.test(rule.parent.name || "")) return;

      rule.selectors = rule.selectors.map((raw) => {
        const s = raw.trim();
        if (!s) return s;
        // style.scss 里已经写死 #app-container 的编辑器布局规则保持原样，不要在菜单槽上套用布局
        if (s.includes("#app-container")) return s;
        // 折叠态挂在 #app-container 本身；render-window 弹窗态是 body 上的 class
        if (s.startsWith(".collapsed")) return `#app-container${s}`;
        // body/html/:root 重置只作用编辑器本体
        if (/^body(\.|$|\s)/.test(s)) return s.replace(/^body/, "#app-container");
        if (/^(html|:root)(\b|$)/.test(s)) return s.replace(/^(html|:root)/, "#app-container");
        return `${scope} ${s}`;
      });
    },
  };
}

// Tauri 期望一个固定端口；strictPort 避免端口被占时静默切换导致窗口白屏
export default defineConfig({
  plugins: [supersplatSvgDataUri(), vue()],
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  css: {
    postcss: {
      plugins: [scopeSuperSplatCss() as never],
    },
    preprocessorOptions: {
      scss: {
        // SuperSplat 的 style.scss 直接 `@use 'pcui-theme-grey.scss'`
        loadPaths: [fileURLToPath(new URL("./node_modules/@playcanvas/pcui/dist", import.meta.url))],
      },
    },
  },
  clearScreen: false,
  // 宿主 tsconfig 开启了 verbatimModuleSyntax（用于 vue-tsc 严格检查），但 SuperSplat 上游
  // 沿用 TS 默认的「类型导入自动擦除」写法（import { SomeType } 不带 type / export { Types }）。
  // esbuild 默认会读 tsconfig 的 verbatimModuleSyntax 而保留这些类型导入，导致 Rollup 找不到导出；
  // 这里显式关掉它以兼容上游源码。
  esbuild: {
    tsconfigRaw: {
      compilerOptions: {
        target: "es2022",
        useDefineForClassFields: true,
        verbatimModuleSyntax: false,
      },
    },
  },
  worker: { format: "es" },
  // 仓库根同时放了 engines/ 和 build/（上万文件、大量 .html）。不限制的话 Vite 的依赖预构建会把
  // 它们全部当入口去扫描，dev 服务器启动后卡死，Tauri 窗口加载不出来 → 白屏。
  optimizeDeps: {
    entries: ["index.html"],
  },
  server: {
    // 1420、1460 都可能落进 Windows Hyper-V 的动态保留端口段（本机当前保留 1391–1490），
    // 被保留时 Vite 监听会报 EACCES；5178 避开保留段与微信等常用端口，固定使用
    host: "127.0.0.1",
    port: 5178,
    strictPort: true,
    watch: {
      ignored: [
        "**/src-tauri/**",
        "**/engines/**",
        "**/build/**",
        "**/release/**",
        "**/dist/**",
        "**/docs/**",
        "**/.git/**",
      ],
    },
  },
  build: {
    target: "chrome110",
    sourcemap: false,
  },
});