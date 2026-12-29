import { Container, Element, Label } from '@playcanvas/pcui';

import type { Events } from '../events';
import type { RecentStore } from '../recent-files';
import { recentImports } from '../recent-files';
import type { ShortcutManager } from '../shortcut-manager';

import { i18n } from './localization';
import type { MenuItem } from './menu-panel';
import { MenuPanel } from './menu-panel';
import arrowSvg from './svg/arrow.svg';
import collapseSvg from './svg/collapse.svg';
import selectDelete from './svg/delete.svg';
import editRedo from './svg/edit-redo.svg';
import editUndo from './svg/edit-undo.svg';
import sceneExport from './svg/export.svg';
import sceneImport from './svg/import.svg';
import logoSvg from './svg/logo.svg';
import selectAll from './svg/select-all.svg';
import selectDuplicate from './svg/select-duplicate.svg';
import selectInverse from './svg/select-inverse.svg';
import selectLock from './svg/select-lock.svg';
import selectNone from './svg/select-none.svg';
import selectSeparate from './svg/select-separate.svg';
import selectUnlock from './svg/select-unlock.svg';

const createSvg = (svgString: string) => {
    const decodedStr = decodeURIComponent(svgString.substring('data:image/svg+xml,'.length));
    return new Element({
        dom: new DOMParser().parseFromString(decodedStr, 'image/svg+xml').documentElement
    });
};

// Rebuild a recent-entries submenu (one row per entry, then a clear action)
// when its parent menu opens. Returns whether there are any entries.
const refreshRecentMenu = async <T extends { name: string }>(
    panel: MenuPanel,
    store: RecentStore<T & { date: number }>,
    onSelect: (entry: T) => void,
    clearKey: string
) => {
    try {
        const entries = await store.get();
        const items: MenuItem[] = entries.map((entry) => {
            return {
                text: entry.name,
                onSelect: () => onSelect(entry)
            };
        });

        if (items.length > 0) {
            items.push({}); // separator
            items.push({
                text: () => i18n.t(clearKey),
                icon: createSvg(selectDelete),
                onSelect: () => store.clear()
            });
        }

        panel.setItems(items);
        return items.length > 0;
    } catch (error) {
        console.error('Failed to load recent files:', error);
        return false;
    }
};

class Menu extends Container {
    constructor(events: Events, args = {}) {
        args = {
            ...args,
            id: 'menu'
        };

        super(args);

        const menubar = new Container({
            id: 'menu-bar'
        });

        menubar.dom.addEventListener('pointerdown', (event) => {
            event.stopPropagation();
        });

        const scene = new Label({
            class: 'menu-option'
        });
        i18n.bindText(scene, 'menu.file');

        const edit = new Label({
            class: 'menu-option'
        });
        i18n.bindText(edit, 'menu.edit');

        const render = new Label({
            class: 'menu-option'
        });
        i18n.bindText(render, 'menu.render');

        const selection = new Label({
            class: 'menu-option'
        });
        i18n.bindText(selection, 'menu.select');

        // 源码级集成到 MeshSplat 后不再是独立网页，点 logo 不能跳去 superspl.at（会把宿主页面带走）
        const requestNavigateHome = () => {};

        const toggleCollapsed = () => {
            // 折叠态挂在编辑器根容器上（CSS 里 .collapsed #menu-bar 等规则会匹配）
            const root = document.getElementById('app-container') ?? document.body;
            root.classList.toggle('collapsed');
        };

        // 窄视口默认折叠菜单（实际初始判断在 EditorUI 挂载到宿主容器后做，这里保留独立运行兜底）
        const viewportHost = document.getElementById('ss-host') ?? document.body;
        if (viewportHost.clientWidth > 0 && viewportHost.clientWidth < 600) {
            const root = document.getElementById('app-container');
            if (root) root.classList.add('collapsed');
        }

        const collapse = createSvg(collapseSvg);
        collapse.dom.classList.add('menu-icon');
        collapse.dom.setAttribute('id', 'menu-collapse');
        collapse.dom.addEventListener('click', toggleCollapsed);

        const arrow = createSvg(arrowSvg);
        arrow.dom.classList.add('menu-icon');
        arrow.dom.setAttribute('id', 'menu-arrow');
        arrow.dom.addEventListener('click', toggleCollapsed);

        // SuperSplat home: leftmost, before File. Mark + wordmark; the
        // wordmark hides when the menubar is collapsed.
        const logo = createSvg(logoSvg);
        logo.dom.setAttribute('id', 'menu-logo');

        const wordmark = new Label({
            id: 'menu-wordmark',
            text: 'SuperSplat'
        });

        const home = new Container({
            id: 'menu-home'
        });
        home.dom.setAttribute('role', 'link');
        home.dom.setAttribute('tabindex', '0');
        home.dom.setAttribute('aria-label', 'SuperSplat');
        home.dom.setAttribute('title', 'SuperSplat');
        home.dom.addEventListener('click', requestNavigateHome);
        home.dom.addEventListener('keydown', (event: KeyboardEvent) => {
            if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                requestNavigateHome();
            }
        });
        home.append(logo);
        home.append(wordmark);

        const separator = new Element({ id: 'menu-separator' });

        const buttonsContainer = new Container({
            id: 'menu-bar-options'
        });
        buttonsContainer.append(home);
        buttonsContainer.append(separator);
        buttonsContainer.append(scene);
        buttonsContainer.append(edit);
        buttonsContainer.append(selection);
        buttonsContainer.append(render);
        buttonsContainer.append(collapse);
        buttonsContainer.append(arrow);

        menubar.append(buttonsContainer);

        // Get the shortcut manager for displaying keyboard shortcuts
        const shortcutManager: ShortcutManager = events.invoke('shortcutManager');

        const importRecentMenuPanel = new MenuPanel([]);

        const fileMenuPanel = new MenuPanel([
            {
                text: () => i18n.t('menu.file.import', { ellipsis: true }),
                icon: createSvg(sceneImport),
                onSelect: async () => {
                    await events.invoke('scene.import');
                }
            },
            {
                text: () => i18n.t('menu.file.import-recent'),
                icon: createSvg(sceneImport),
                subMenu: importRecentMenuPanel,
                isEnabled: () =>
                    refreshRecentMenu(
                        importRecentMenuPanel,
                        recentImports,
                        (entry) => events.invoke('scene.importRecent', entry),
                        'menu.file.import-recent.clear'
                    )
            }
        ]);

        // track undo/redo availability for menu item enablement
        let canUndo = false;
        let canRedo = false;
        events.on('edit.canUndo', (value: boolean) => {
            canUndo = value;
        });
        events.on('edit.canRedo', (value: boolean) => {
            canRedo = value;
        });

        const editMenuPanel = new MenuPanel([
            {
                text: () => i18n.t('menu.edit.undo'),
                icon: createSvg(editUndo),
                extra: shortcutManager.formatShortcut('edit.undo'),
                isEnabled: () => canUndo,
                onSelect: () => events.fire('edit.undo')
            },
            {
                text: () => i18n.t('menu.edit.redo'),
                icon: createSvg(editRedo),
                extra: shortcutManager.formatShortcut('edit.redo'),
                isEnabled: () => canRedo,
                onSelect: () => events.fire('edit.redo')
            },
            {
                // separator
            },
            {
                text: () => i18n.t('menu.edit.duplicate'),
                icon: createSvg(selectDuplicate),
                isEnabled: () => events.invoke('selection.splats'),
                onSelect: () => events.fire('edit.duplicate')
            },
            {
                text: () => i18n.t('menu.edit.separate'),
                icon: createSvg(selectSeparate),
                isEnabled: () => events.invoke('selection.splats'),
                onSelect: () => events.fire('edit.separate')
            }
        ]);

        const selectionMenuPanel = new MenuPanel([
            {
                text: () => i18n.t('menu.select.all'),
                icon: createSvg(selectAll),
                extra: shortcutManager.formatShortcut('select.all'),
                onSelect: () => events.fire('select.all')
            },
            {
                text: () => i18n.t('menu.select.none'),
                icon: createSvg(selectNone),
                extra: shortcutManager.formatShortcut('select.none'),
                onSelect: () => events.fire('select.none')
            },
            {
                text: () => i18n.t('menu.select.invert'),
                icon: createSvg(selectInverse),
                extra: shortcutManager.formatShortcut('select.invert'),
                onSelect: () => events.fire('select.invert')
            },
            {
                // separator
            },
            {
                text: () => i18n.t('menu.select.lock'),
                icon: createSvg(selectLock),
                extra: shortcutManager.formatShortcut('select.hide'),
                isEnabled: () => events.invoke('selection.splats'),
                onSelect: () => events.fire('select.hide')
            },
            {
                text: () => i18n.t('menu.select.unlock'),
                icon: createSvg(selectUnlock),
                extra: shortcutManager.formatShortcut('select.unhide'),
                onSelect: () => events.fire('select.unhide')
            },
            {
                text: () => i18n.t('menu.select.delete'),
                icon: createSvg(selectDelete),
                extra: shortcutManager.formatShortcut('select.delete'),
                isEnabled: () => events.invoke('selection.splats'),
                onSelect: () => events.fire('select.delete')
            },
            {
                text: () => i18n.t('menu.select.reset'),
                onSelect: () => events.fire('scene.reset')
            }
        ]);

        const renderMenuPanel = new MenuPanel([
            {
                text: () => i18n.t('menu.render.preview'),
                onSelect: () => events.fire('renderWindow.setVisible', true)
            },
            {
                // separator
            },
            {
                text: () => i18n.t('menu.render.image', { ellipsis: true }),
                icon: createSvg(sceneExport),
                onSelect: async () => await events.invoke('show.imageSettingsDialog')
            },
            {
                text: () => i18n.t('menu.render.video', { ellipsis: true }),
                icon: createSvg(sceneExport),
                onSelect: async () => await events.invoke('show.videoSettingsDialog')
            }
        ]);

        this.append(menubar);
        this.append(fileMenuPanel);
        this.append(importRecentMenuPanel);
        this.append(editMenuPanel);
        this.append(selectionMenuPanel);
        this.append(renderMenuPanel);

        const options: { dom: HTMLElement; menuPanel: MenuPanel }[] = [
            {
                dom: scene.dom,
                menuPanel: fileMenuPanel
            },
            {
                dom: edit.dom,
                menuPanel: editMenuPanel
            },
            {
                dom: selection.dom,
                menuPanel: selectionMenuPanel
            },
            {
                dom: render.dom,
                menuPanel: renderMenuPanel
            }
        ];

        options.forEach((option) => {
            const activate = () => {
                option.menuPanel.position(option.dom, 'bottom', 2);
                options.forEach((opt) => {
                    opt.menuPanel.hidden = opt !== option;
                });
            };

            option.dom.addEventListener('pointerdown', () => {
                if (!option.menuPanel.hidden) {
                    option.menuPanel.hidden = true;
                } else {
                    activate();
                }
            });

            option.dom.addEventListener('pointerenter', () => {
                if (!options.every((opt) => opt.menuPanel.hidden)) {
                    activate();
                }
            });
        });

        const checkEvent = (event: PointerEvent) => {
            if (!this.dom.contains(event.target as Node)) {
                options.forEach((opt) => {
                    opt.menuPanel.hidden = true;
                });
            }
        };

        window.addEventListener('pointerdown', checkEvent, true);
        window.addEventListener('pointerup', checkEvent, true);
    }
}

export { Menu };
