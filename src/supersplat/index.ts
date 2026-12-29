import './ui/scss/style.scss';

import { version as pcuiVersion, revision as pcuiRevision } from '@playcanvas/pcui';
import { version as stVersion, revision as stRevision } from '@playcanvas/splat-transform';
import { version as engineVersion, revision as engineRevision } from 'playcanvas';

import { version as appVersion } from './version.json';

import { main } from './main';

export type { SuperSplatHandle } from './main';

// print out versions of dependent packages
// NOTE: add dummy style reference to prevent tree shaking
console.log(
    `SuperSplat v${appVersion} | SplatTransform v${stVersion} (${stRevision}) | Engine v${engineVersion} (${engineRevision}) | PCUI v${pcuiVersion} (${pcuiRevision})`
);

/**
 * 把 SuperSplat 编辑器源码级挂载到指定容器（MeshSplat 的中间视口），
 * 不再使用 iframe + public/supersplat 独立构建产物。
 */
const mountSuperSplat = main;

export { mountSuperSplat };