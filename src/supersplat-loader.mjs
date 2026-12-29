// SuperSplat 源码集成的薄入口（.mjs，避免宿主 vue-tsc 用严格模式去检查上游宽松代码）。
// Vite 会把这个动态 import 打成独立 chunk，编辑器代码只在需要时加载。
export function loadSuperSplat() {
  return import("./supersplat/index.ts");
}