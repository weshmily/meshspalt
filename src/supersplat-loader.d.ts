declare module "@/supersplat-loader.mjs" {
  export interface SuperSplatHandle {
    readonly mesh: {
      readonly name: string;
      readonly vertexCount: number;
      readonly triangleCount: number;
      readonly visible: boolean;
      readonly center: { x: number; y: number; z: number };
      readonly radius: number;
    } | null;
    readonly splats: Array<{ readonly name: string; readonly visible: boolean }>;
    loadSplat(name: string, buffer: ArrayBuffer): Promise<void>;
    loadMesh(name: string, buffer: ArrayBuffer): Promise<void>;
    reset(): Promise<void>;
    setVisible(kind: "splat" | "mesh", visible: boolean): Promise<void>;
    exportSplatPly(onChunk: (chunk: Uint8Array) => Promise<void>): Promise<number>;
    focus(): void;
    meshFocus(): void;
  }

  export function loadSuperSplat(): Promise<{
    mountSuperSplat(container: HTMLElement): Promise<SuperSplatHandle>;
  }>;
}