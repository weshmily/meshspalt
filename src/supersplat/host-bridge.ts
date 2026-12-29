import type { FileSystem } from '@playcanvas/splat-transform';

import { ElementType } from './element';
import type { Events } from './events';
import { MeshModel } from './mesh-model';
import type { Scene } from './scene';
import type { Splat } from './splat';
import { writeSplatFile } from './splat-serialize';

/**
 * MeshSplat 宿主 ↔ SuperSplat 编辑器的同进程桥接（源码级集成，不再走 iframe/postMessage）。
 *
 * 宿主直接调用：
 *   - loadSplat(name, buffer) → 走 SuperSplat 官方 import 链路导入高斯 PLY
 *   - loadMesh(name, buffer)  → 作为 MeshModel 加入场景（场景管理器可见、可开关）
 *   - reset()                → 清空当前任务场景（高斯 + 网格 + 选中 + 相机）
 *   - setVisible(kind, vis)   → 切换高斯 / 网格显隐
 *   - focus() / meshFocus()   → 按场景包围盒取景
 */

export type HostLayerKind = 'splat' | 'mesh';

export interface HostBridge {
    readonly mesh: MeshModel | null;
    readonly splats: Splat[];
    loadSplat(name: string, buffer: ArrayBuffer): Promise<void>;
    loadMesh(name: string, buffer: ArrayBuffer): Promise<void>;
    reset(): Promise<void>;
    setVisible(kind: HostLayerKind, visible: boolean): Promise<void>;
    exportSplatPly(onChunk: (chunk: Uint8Array) => Promise<void>): Promise<number>;
    focus(): void;
    meshFocus(): void;
}

const registerHostBridge = (events: Events, scene: Scene): HostBridge => {
    let splats: Splat[] = [];
    let mesh: MeshModel | null = null;
    let splatVisible = true;
    let meshVisible = true;

    const applyVisibility = () => {
        for (const s of splats) s.entity.enabled = splatVisible;
        if (mesh) mesh.visible = meshVisible;
        scene.forceRender = true;
    };

    const focusSplat = () => {
        const splat = splats[0];
        if (!splat) return;
        const bound = splat.worldBound;
        if (!bound) return;
        // 先强制重算一次 scene.bound：相机的 onBoundChanged 会把 sceneRadius 更新到新场景，
        // 否则对焦比例会按旧半径计算，等下一帧重算包围盒时相机又被拉回很远处
        scene.boundDirty = true;
        const sceneBound = scene.bound;
        scene.camera.focus({
            focalPoint: bound.center.clone(),
            radius:
                Math.max(0.01, bound.halfExtents.length() / sceneBound.halfExtents.length()) *
                sceneBound.halfExtents.length(),
            speed: 0
        });
        scene.camera.onUpdate(0);
        scene.forceRender = true;
    };

    const focusScene = () => {
        scene.boundDirty = true;
        const bound = scene.bound;
        if (!bound || !Number.isFinite(bound.center.x)) return;
        scene.camera.focus({
            focalPoint: bound.center.clone(),
            radius: Math.max(0.01, bound.halfExtents.length()),
            speed: 0
        });
        scene.camera.onUpdate(0);
        scene.forceRender = true;
    };

    const loadSplat = async (name: string, buffer: ArrayBuffer) => {
        const filename = name && /\.ply$/i.test(name) ? name : 'splat.ply';
        try {
            // SuperSplat 的 import 事件接收与拖拽/打开文件一致的结构
            const contents = new File([buffer], filename);
            await events.invoke('import', [{ filename, contents }]);
            splats = scene.getElementsByType(ElementType.splat) as Splat[];
            if (splats.length === 0) throw new Error('SuperSplat 没有导入出任何高斯图层');
            applyVisibility();
            focusSplat();
        } catch (err) {
            throw new Error(`SuperSplat 导入高斯失败：${String((err as Error)?.message ?? err)}`, { cause: err });
        }
    };

    const loadMesh = async (name: string, buffer: ArrayBuffer) => {
        try {
            if (mesh) {
                mesh.destroy();
                mesh = null;
            }
            const model = new MeshModel(scene, name || 'mesh.ply', buffer);
            await scene.add(model);
            mesh = model;
            model.visible = meshVisible;
            applyVisibility();
            // 没有高斯时（纯网格任务），把相机对准网格；有高斯时以高斯取景为主
            if (splats.length === 0) focusScene();
        } catch (err) {
            throw new Error(`SuperSplat 导入网格模型失败：${String((err as Error)?.message ?? err)}`, { cause: err });
        }
    };

    const reset = async () => {
        // 与 SuperSplat 的「新建文档」走同一组清场事件：不弹确认框，直接清空场景/撤销栈/相机
        events.fire('scene.clear');
        events.fire('camera.reset');
        events.fire('doc.setName', null);
        splats = [];
        mesh = null;
        splatVisible = true;
        meshVisible = true;
        scene.forceRender = true;
    };

    const setVisible = async (kind: HostLayerKind, visible: boolean) => {
        if (kind === 'splat') {
            splatVisible = visible;
        } else {
            meshVisible = visible;
        }
        applyVisibility();
    };

    // 把当前场景里（可能已在 SuperSplat 里删除/变换/编辑过）的高斯重新序列化成 PLY，
// 逐块回调给宿主写盘。不在这里攒整份文件，大模型导出也不会把 WebView 内存撑爆。
    const exportSplatPly = async (onChunk: (chunk: Uint8Array) => Promise<void>): Promise<number> => {
        const current = scene.getElementsByType(ElementType.splat) as Splat[];
        if (current.length === 0) {
            throw new Error('当前场景里没有可导出的高斯图层');
        }
        let totalBytes = 0;
        // splat-transform 的 Writer 支持异步 write：每块写完再继续下一块，天然限流
        const streamFs: FileSystem = {
            createWriter: () => ({
                get bytesWritten() {
                    return totalBytes;
                },
                async write(data: Uint8Array) {
                    await onChunk(data);
                    totalBytes += data.byteLength;
                },
                async close() {},
                async abort() {}
            }),
            async mkdir() {}
        };
        await writeSplatFile(
            current,
            { antiAlias: events.invoke('view.antiAlias') },
            'ply',
            'output.ply',
            {},
            streamFs
        );
        if (totalBytes === 0) {
            throw new Error('当前场景没有可导出的高斯点（可能已全部删除）');
        }
        return totalBytes;
    };

    return {
        get mesh() {
            return mesh;
        },
        get splats() {
            return splats;
        },
        loadSplat,
        loadMesh,
        reset,
        setVisible,
        exportSplatPly,
        focus: () => focusScene(),
        meshFocus: () => focusScene()
    };
};

export { registerHostBridge };