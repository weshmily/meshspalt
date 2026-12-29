import type { Events } from './events';

/**
 * Modifier key requirement state.
 * - 'required': modifier must be pressed
 * - 'forbidden': modifier must NOT be pressed (default if unspecified)
 * - 'optional': don't care either way
 */
type ModifierState = 'required' | 'forbidden' | 'optional';

/**
 * A shortcut binding definition.
 */
interface ShortcutBinding {
    keys?: string[]; // list of keys
    codes?: string[]; // list of codes
    ctrl?: ModifierState;
    shift?: ModifierState;
    alt?: ModifierState;
    held?: boolean;
    repeat?: boolean; // whether to fire on keyboard repeat events (for non-held shortcuts)
    capture?: boolean; // whether to use capture phase for the event listener
}

/**
 * Options for registering a shortcut handler.
 * Extends ShortcutBinding with event/func handler.
 */
interface ShortcutOptions extends ShortcutBinding {
    event?: string;
    func?: (down?: boolean) => void;
}

/**
 * Check if a modifier key state matches the requirement.
 */
const checkMod = (requirement: ModifierState | undefined, isPressed: boolean): boolean => {
    switch (requirement) {
        case 'required':
            return isPressed;
        case 'optional':
            return true;
        case 'forbidden':
        default:
            return !isPressed;
    }
};

// keys that focusable controls (buttons, selects, sliders) handle themselves;
// while such an element has focus these must not fire global shortcuts
const controlKeys = new Set([
    'Enter',
    ' ',
    'Tab',
    'ArrowUp',
    'ArrowDown',
    'ArrowLeft',
    'ArrowRight',
    'Home',
    'End',
    'PageUp',
    'PageDown'
]);

// input types whose value can be entered as text; unlike checkbox/radio/range
// controls, these own every key while focused
const textInputTypes = new Set([
    'text',
    'search',
    'email',
    'url',
    'tel',
    'password',
    'number',
    'date',
    'datetime-local',
    'month',
    'time',
    'week'
]);

// true if the focused element owns this key press: text entry contexts and
// modal overlays (marked with .blocks-shortcuts) own all keys, any other
// focused control owns only the keys such controls handle (controlKeys).
// everything else falls through to the global shortcuts.
const shortcutsHost = document.getElementById('ss-host');
let shortcutsEditorActive = !shortcutsHost;
if (shortcutsHost) {
    // 源码级集成后事件监听挂在同一个 window 上：只有最近一次点击落在 SuperSplat 编辑器内
    // （或焦点仍在编辑器内）时才响应快捷键，避免在宿主任务列表里按 Delete/空格误操作高斯。
    // SuperSplat 菜单栏合并进宿主顶栏后位于 #ss-menu-slot，点菜单项也算编辑器活跃。
    const updateEditorActive = (target: EventTarget | null) => {
        if (!(target instanceof Node)) {
            shortcutsEditorActive = false;
            return;
        }
        const menuSlot = document.getElementById('ss-menu-slot');
        shortcutsEditorActive = shortcutsHost.contains(target) || !!menuSlot?.contains(target);
    };
    document.addEventListener('pointerdown', (e) => updateEditorActive(e.target), true);
    document.addEventListener('focusin', (e) => updateEditorActive(e.target), true);
}

// true if the focused element owns this key press: text entry contexts and
// modal overlays (marked with .blocks-shortcuts) own all keys, any other
// focused control owns only the keys such controls handle (controlKeys).
// everything else falls through to the global shortcuts.
const targetConsumesKey = (e: KeyboardEvent): boolean => {
    const target = e.target;
    if (!(target instanceof Element) || target === document.body) {
        return false;
    }
    if (target.closest('textarea, [contenteditable], .blocks-shortcuts')) {
        return true;
    }
    const input = target.closest('input');
    if (input && textInputTypes.has(input.type)) {
        return true;
    }
    return controlKeys.has(e.key);
};

class Shortcuts {
    shortcuts: ShortcutOptions[] = [];

    constructor(events: Events) {
        const shortcuts = this.shortcuts;

        const handleEvent = (e: KeyboardEvent, down: boolean, capture: boolean) => {
            if (!shortcutsEditorActive) return;

            // skip keys owned by the focused element (text entry, modals, control keys)
            if (targetConsumesKey(e)) return;

            const isCtrlKey = e.code.startsWith('Control');
            const isShiftKey = e.code.startsWith('Shift');
            const isAltKey = e.code.startsWith('Alt');

            for (let i = 0; i < shortcuts.length; i++) {
                const options = shortcuts[i];

                const ctrlMatch = isCtrlKey || checkMod(options.ctrl, !!(e.ctrlKey || e.metaKey));
                const shiftMatch = isShiftKey || checkMod(options.shift, e.shiftKey);
                const altMatch = isAltKey || checkMod(options.alt, e.altKey);

                // Match if key matches keys array OR code matches codes array
                const keyMatches =
                    (options.keys?.some((k) => k.toLowerCase() === e.key.toLowerCase()) ||
                        options.codes?.some((c) => c === e.code)) ??
                    false;

                if (keyMatches && (options.capture ?? false) === capture && ctrlMatch && shiftMatch && altMatch) {
                    // consume the event
                    e.stopPropagation();
                    e.preventDefault();

                    if (options.held) {
                        // Skip repeated keydown events, but fire on initial down and all up events
                        if (down && e.repeat) {
                            return;
                        }
                    } else {
                        // Non-held: ignore up events
                        // Also ignore repeated keydown events unless repeat is explicitly allowed
                        if (!down || (e.repeat && !options.repeat)) return;
                    }

                    if (options.event) {
                        // Only pass 'down' state for held shortcuts
                        if (options.held) {
                            events.fire(options.event, down);
                        } else {
                            events.fire(options.event);
                        }
                    } else {
                        options.func(down);
                    }

                    break;
                }
            }
        };

        // register keyboard handler
        document.addEventListener('keydown', (e) => {
            handleEvent(e, true, false);
        });

        document.addEventListener('keyup', (e) => {
            handleEvent(e, false, false);
        });

        // also handle capture phase
        document.addEventListener(
            'keydown',
            (e) => {
                handleEvent(e, true, true);
            },
            true
        );

        document.addEventListener(
            'keyup',
            (e) => {
                handleEvent(e, false, true);
            },
            true
        );
    }

    register(options: ShortcutOptions) {
        this.shortcuts.push(options);
    }
}

export { Shortcuts, type ModifierState, type ShortcutBinding };
