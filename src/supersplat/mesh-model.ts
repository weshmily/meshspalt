import type { GraphicsDevice } from 'playcanvas';
import {
    BoundingBox,
    CULLFACE_NONE,
    Entity,
    Mesh,
    MeshInstance,
    PRIMITIVE_TRIANGLES,
    SEMANTIC_ATTR11,
    SEMANTIC_ATTR12,
    SEMANTIC_COLOR,
    SEMANTIC_POSITION,
    ShaderMaterial,
    TYPE_FLOAT32,
    Vec3,
    VertexBuffer,
    VertexFormat
} from 'playcanvas';

import { Element, ElementType } from './element';
import type { Scene } from './scene';
import type { Serializer } from './serializer';

/**
 * MeshSplat 的网格模型图层，直接作为 SuperSplat 场景里的一个普通 Element
 * （ElementType.model），用 PlayCanvas 的 Mesh / MeshInstance 在 worldLayer 上绘制。
 *
 * 数据来自后端 src-tauri/src/preview.rs 的 MSPT：
 *   40 字节头（magic / version / count / flags / aabb[6]）
 *   + count 个 f32 xyz（后端已换成 (x, -z, y)）
 *   + 可选 count 个 u8 rgb
 *   + flags bit1 时可选的 u32 三角面索引
 *
 * 坐标系：SuperSplat 加载 PLY 时会给高斯套 Rz(180°)，而 MSPT 是 Rx(+90°) 后的坐标，
 * 因此网格世界坐标 = (-x, -z, -y)。
 */

const MSPT_MAGIC = 0x4d535054;
const MSPT_HEADER = 40;
const FLAG_COLOR = 1;
const FLAG_FACES = 2;

const meshVertexWGSL = /* wgsl */ `
attribute vertex_position: vec3f;
attribute vertex_color: vec4f;

uniform matrix_model: mat4x4f;
uniform matrix_viewProjection: mat4x4f;

varying vColor: vec4f;
varying vWorld: vec3f;

@vertex
fn vertexMain(input: VertexInput) -> VertexOutput {
    var output: VertexOutput;

    let world = uniform.matrix_model * vec4f(input.vertex_position, 1.0);
    output.position = uniform.matrix_viewProjection * world;
    output.vWorld = world.xyz;
    output.vColor = input.vertex_color;
    return output;
}
`;

const meshFragmentWGSL = /* wgsl */ `
varying vColor: vec4f;
varying vWorld: vec3f;

@fragment
fn fragmentMain(input: FragmentInput) -> FragmentOutput {
    var output: FragmentOutput;

    // 网格 PLY 大多没有带法线，用屏幕空间导数算面法线做一层简单的方向光，避免纯色发平
    let n = normalize(cross(dpdx(input.vWorld), dpdy(input.vWorld)));
    let l = normalize(vec3f(0.35, 0.75, 0.55));
    let diff = 0.45 + 0.55 * abs(dot(n, l));
    let linear = pow(max(input.vColor.rgb, vec3f(0.0)), vec3f(2.2));
    output.color = vec4f(linear * diff, 1.0);
    return output;
}
`;

// 没有三角面的普通点云 fallback：保持原来实例化公告板点云的画法
const pointVertexWGSL = /* wgsl */ `
attribute vertex_position: vec3f;
attribute instance_center: vec3f;
attribute instance_color: vec3f;

uniform matrix_model: mat4x4f;
uniform matrix_viewProjection: mat4x4f;
uniform viewportSize: vec2f;
uniform pointSize: f32;

varying vColor: vec4f;

@vertex
fn vertexMain(input: VertexInput) -> VertexOutput {
    var output: VertexOutput;

    let world = uniform.matrix_model * vec4f(input.instance_center, 1.0);
    let clip = uniform.matrix_viewProjection * world;

    let ndc = input.vertex_position.xy * (uniform.pointSize * 2.0) / max(uniform.viewportSize, vec2f(1.0));
    output.position = vec4f(clip.xy + ndc * clip.w, clip.z, clip.w);

    let c = input.instance_color;
    output.vColor = vec4f(pow(max(c, vec3f(0.0)), vec3f(2.2)), 1.0);
    return output;
}
`;

const pointFragmentWGSL = /* wgsl */ `
varying vColor: vec4f;

@fragment
fn fragmentMain(input: FragmentInput) -> FragmentOutput {
    var output: FragmentOutput;
    output.color = input.vColor;
    return output;
}
`;

export type MeshModelStats = {
    vertices: number;
    triangles: number;
    center: Vec3;
    radius: number;
};

export class MeshModel extends Element {
    entity: Entity;
    vertexCount = 0;
    triangleCount = 0;
    center = new Vec3();
    radius = 0;

    private _name: string;
    private _visible = true;
    private device: GraphicsDevice;
    private worldLayerId: number;
    private boundStorage = new BoundingBox();
    private mesh: Mesh;
    private material: ShaderMaterial;
    private meshInstance: MeshInstance;
    private vertexBuffer: VertexBuffer | null = null;
    private lastViewport = '';
    private onAppUpdate: (() => void) | null = null;

    constructor(scene: Scene, name: string, buffer: ArrayBuffer) {
        super(ElementType.model);
        this._name = name || 'mesh.ply';
        this.device = scene.graphicsDevice;
        this.worldLayerId = scene.worldLayer.id;

        const view = new DataView(buffer);
        if (buffer.byteLength < MSPT_HEADER || view.getUint32(0, true) !== MSPT_MAGIC) {
            throw new Error('不是有效的 MSPT 网格预览数据');
        }
        const vertexCount = view.getUint32(8, true);
        const flags = view.getUint32(12, true);
        const hasColor = (flags & FLAG_COLOR) !== 0;
        const hasFaces = (flags & FLAG_FACES) !== 0;

        const positionsOffset = MSPT_HEADER;
        const colorsOffset = positionsOffset + vertexCount * 12;
        const indicesOffset = colorsOffset + (hasColor ? vertexCount * 3 : 0);
        const need = hasFaces ? indicesOffset + 4 : indicesOffset;
        if (buffer.byteLength < need) {
            throw new Error('MSPT 网格模型数据不完整');
        }

        this.vertexCount = vertexCount;
        const srcPos = new Float32Array(buffer, positionsOffset, vertexCount * 3);

        // 世界坐标 + 包围盒
        const positions = new Float32Array(vertexCount * 3);
        const min = new Vec3(Infinity, Infinity, Infinity);
        const max = new Vec3(-Infinity, -Infinity, -Infinity);
        for (let i = 0; i < vertexCount; i++) {
            const x = -srcPos[i * 3 + 0];
            const y = -srcPos[i * 3 + 2];
            const z = -srcPos[i * 3 + 1];
            positions[i * 3] = x;
            positions[i * 3 + 1] = y;
            positions[i * 3 + 2] = z;
            if (x < min.x) min.x = x;
            if (y < min.y) min.y = y;
            if (z < min.z) min.z = z;
            if (x > max.x) max.x = x;
            if (y > max.y) max.y = y;
            if (z > max.z) max.z = z;
        }
        if (vertexCount > 0) {
            this.center = min.clone().add(max).mulScalar(0.5);
            this.radius = Math.max(max.clone().sub(min).length() * 0.5, 1e-3);
            this.boundStorage.center.copy(this.center);
            this.boundStorage.halfExtents.copy(max).sub(min).mulScalar(0.5);
        } else {
            this.boundStorage.center.set(0, 0, 0);
            this.boundStorage.halfExtents.set(0.5, 0.5, 0.5);
            this.radius = 1;
        }

        const device = this.device;
        this.entity = new Entity('meshModelEntity');
        this.mesh = new Mesh(device);

        if (hasFaces) {
            const numIndices = Math.floor((buffer.byteLength - indicesOffset) / 4);
            const indices = new Uint32Array(numIndices);
            const iv = new DataView(buffer);
            for (let i = 0; i < numIndices; i++) {
                indices[i] = iv.getUint32(indicesOffset + i * 4, true);
            }
            this.triangleCount = Math.floor(numIndices / 3);

            const colors = new Uint8Array(vertexCount * 4);
            if (hasColor) {
                const rgb = new Uint8Array(buffer, colorsOffset, vertexCount * 3);
                for (let i = 0; i < vertexCount; i++) {
                    colors[i * 4] = rgb[i * 3];
                    colors[i * 4 + 1] = rgb[i * 3 + 1];
                    colors[i * 4 + 2] = rgb[i * 3 + 2];
                    colors[i * 4 + 3] = 255;
                }
            } else {
                for (let i = 0; i < vertexCount; i++) {
                    colors[i * 4] = 209;
                    colors[i * 4 + 1] = 209;
                    colors[i * 4 + 2] = 209;
                    colors[i * 4 + 3] = 255;
                }
            }

            this.mesh.setPositions(positions);
            this.mesh.setColors32(colors);
            this.mesh.setIndices(indices);
            this.mesh.update(PRIMITIVE_TRIANGLES);

            this.material = new ShaderMaterial({
                uniqueName: 'meshsplatMeshModel',
                attributes: {
                    vertex_position: SEMANTIC_POSITION,
                    vertex_color: SEMANTIC_COLOR
                },
                vertexWGSL: meshVertexWGSL,
                fragmentWGSL: meshFragmentWGSL
            });
            this.material.cull = CULLFACE_NONE;
            this.material.depthTest = true;
            this.material.depthWrite = true;
            this.material.update();

            this.meshInstance = new MeshInstance(this.mesh, this.material);
            this.meshInstance.cull = false;
        } else {
            // 没有面数据的旧 MSPT：按点云显示
            this.mesh.setPositions(new Float32Array([-1, -1, 0, 1, -1, 0, -1, 1, 0, 1, 1, 0]));
            this.mesh.setIndices(new Uint16Array([0, 1, 2, 2, 1, 3]));
            this.mesh.update(PRIMITIVE_TRIANGLES);

            const data = new Float32Array(vertexCount * 6);
            if (hasColor) {
                const rgb = new Uint8Array(buffer, colorsOffset, vertexCount * 3);
                for (let i = 0; i < vertexCount; i++) {
                    data[i * 6] = positions[i * 3];
                    data[i * 6 + 1] = positions[i * 3 + 1];
                    data[i * 6 + 2] = positions[i * 3 + 2];
                    data[i * 6 + 3] = rgb[i * 3] / 255;
                    data[i * 6 + 4] = rgb[i * 3 + 1] / 255;
                    data[i * 6 + 5] = rgb[i * 3 + 2] / 255;
                }
            } else {
                for (let i = 0; i < vertexCount; i++) {
                    data[i * 6] = positions[i * 3];
                    data[i * 6 + 1] = positions[i * 3 + 1];
                    data[i * 6 + 2] = positions[i * 3 + 2];
                    data[i * 6 + 3] = 0.82;
                    data[i * 6 + 4] = 0.82;
                    data[i * 6 + 5] = 0.82;
                }
            }
            const format = new VertexFormat(device, [
                { semantic: SEMANTIC_ATTR11, components: 3, type: TYPE_FLOAT32 },
                { semantic: SEMANTIC_ATTR12, components: 3, type: TYPE_FLOAT32 }
            ]);
            this.vertexBuffer = new VertexBuffer(device, format, Math.max(vertexCount, 1), { data });
            this.material = new ShaderMaterial({
                uniqueName: 'meshsplatMeshPointFallback',
                attributes: {
                    vertex_position: SEMANTIC_POSITION,
                    instance_center: SEMANTIC_ATTR11,
                    instance_color: SEMANTIC_ATTR12
                },
                vertexWGSL: pointVertexWGSL,
                fragmentWGSL: pointFragmentWGSL
            });
            this.material.cull = CULLFACE_NONE;
            this.material.depthTest = true;
            this.material.depthWrite = true;
            this.material.update();
            this.meshInstance = new MeshInstance(this.mesh, this.material);
            this.meshInstance.setInstancing(this.vertexBuffer);
            this.meshInstance.instancingCount = vertexCount;
            this.meshInstance.cull = false;
        }

        this.entity.addComponent('render', { type: 'box' });
        this.entity.render.meshInstances = [this.meshInstance];
        this.entity.render.layers = [this.worldLayerId];
        this.entity.enabled = this._visible;
    }

    set name(value: string) {
        if (value !== this._name) {
            this._name = value;
            this.scene?.events.fire('model.name', this);
        }
    }

    get name() {
        return this._name;
    }

    set visible(value: boolean) {
        if (value !== this._visible) {
            this._visible = value;
            if (this.entity) this.entity.enabled = value;
            if (this.scene) {
                this.scene.forceRender = true;
                this.scene.events.fire('model.visibility', this);
            }
        }
    }

    get visible() {
        return this._visible;
    }

    get worldBound(): BoundingBox | null {
        return this.boundStorage;
    }

    async add() {
        this.scene.contentRoot.addChild(this.entity);
        this.scene.boundDirty = true;

        if (!this.vertexBuffer) {
            // 三角网格不需要每帧传 uniform；点云 fallback 需要知道画布像素尺寸
            this.onAppUpdate = () => this.updateViewport();
            this.scene.app.on('update', this.onAppUpdate);
            this.updateViewport();
        }
    }

    remove() {
        if (this.onAppUpdate) {
            this.scene.app.off('update', this.onAppUpdate);
            this.onAppUpdate = null;
        }
        this.scene.contentRoot.removeChild(this.entity);
        this.scene.boundDirty = true;
        this.scene.forceRender = true;
    }

    serialize(serializer: Serializer) {
        serializer.packa(this.entity.getWorldTransform().data);
        serializer.pack(0);
        serializer.pack(this._visible);
    }

    stats(): MeshModelStats {
        return {
            vertices: this.vertexCount,
            triangles: this.triangleCount,
            center: this.center.clone(),
            radius: this.radius
        };
    }

    destroy() {
        super.destroy();
        this.meshInstance.destroy();
        this.vertexBuffer?.destroy();
        this.material.destroy();
        this.mesh.destroy();
        this.entity.destroy();
    }

    private updateViewport() {
        if (!this.vertexBuffer) return;
        const canvas = this.scene.app.graphicsDevice.canvas as HTMLCanvasElement;
        const w = Math.max(1, canvas.clientWidth || canvas.width || 1);
        const h = Math.max(1, canvas.clientHeight || canvas.height || 1);
        const key = `${w}x${h}`;
        if (key === this.lastViewport) return;
        this.lastViewport = key;
        this.material.setParameter('viewportSize', [w, h]);
        this.material.setParameter('pointSize', 2.0);
    }
}
