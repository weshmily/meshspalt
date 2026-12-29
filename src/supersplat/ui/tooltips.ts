import type { ContainerArgs, Element } from '@playcanvas/pcui';
import { Container, Label } from '@playcanvas/pcui';

type Direction = 'left' | 'right' | 'top' | 'bottom';

// Tooltip text may be a static string or a resolver. A resolver is evaluated
// each time the tooltip is shown, so localized tooltips always reflect the
// current language without any language-change listener.
type TooltipText = string | (() => string);

class Tooltips extends Container {
    register: (target: Element, text: TooltipText, direction?: Direction) => void;
    unregister: (target: Element) => void;
    // hide the tooltip now, for a control that opens something where it shows
    hide: () => void;
    destroy: () => void;

    constructor(args: ContainerArgs = {}) {
        args = {
            ...args,
            class: 'tooltips',
            hidden: true
        };

        super(args);

        // a tooltip is one line, or a name line over a description when its
        // text holds a newline
        const title = new Label({
            class: 'tooltips-title'
        });

        const text = new Label({
            class: 'tooltips-content'
        });

        this.append(title);
        this.append(text);

        const targets = new Map<Element, { dom: HTMLElement; enter: () => void; leave: () => void }>();
        const style = this.dom.style;
        let timer = 0;

        this.hide = () => {
            if (timer >= 0) {
                clearTimeout(timer);
                timer = -1;
            }
            style.display = 'none';
        };

        this.register = (target: Element, textString: TooltipText, _direction: Direction = 'bottom') => {
            const activate = () => {
                // the target may have been destroyed while the show timer ran
                if (!target.dom) {
                    return;
                }
                const rect = target.dom.getBoundingClientRect();
                // 源码级集成后 #app-container 不再占满整个窗口（左边是任务详情、上边是宿主顶栏），
                // 而 tooltip 是相对 #tooltips-container（= #app-container 左上角）绝对定位的，
                // 所以要把视口坐标换算到 #app-container 内的局部坐标，否则整体会偏掉一个容器偏移。
                const root = (this.dom.closest('#app-container') as HTMLElement | null) ?? document.body;
                const rootRect = root.getBoundingClientRect();
                const midx = Math.floor((rect.left + rect.right) * 0.5 - rootRect.left);

                // 统一在按钮正下方显示（不再分上/左/右）
                style.left = `${midx}px`;
                style.top = `${rect.bottom - rootRect.top}px`;
                style.transform = 'translate(-50%, 10px)';

                const full = typeof textString === 'function' ? textString() : textString;
                const newline = full.indexOf('\n');
                title.hidden = newline === -1;
                title.text = newline === -1 ? '' : full.slice(0, newline);
                text.text = newline === -1 ? full : full.slice(newline + 1);
                // inline-block so max-width / wrapping in SCSS apply (inline
                // would stay one long line).
                style.display = 'inline-block';

                // clamp to the editor container so tooltip doesn't go off-screen or get clipped by #app-container
                const tooltipRect = this.dom.getBoundingClientRect();
                if (tooltipRect.left < rootRect.left) {
                    style.left = `${parseFloat(style.left) + (rootRect.left - tooltipRect.left)}px`;
                } else if (tooltipRect.right > rootRect.right) {
                    style.left = `${parseFloat(style.left) - (tooltipRect.right - rootRect.right)}px`;
                }
                if (tooltipRect.bottom > rootRect.bottom) {
                    style.top = `${parseFloat(style.top) - (tooltipRect.bottom - rootRect.bottom)}px`;
                } else if (tooltipRect.top < rootRect.top) {
                    style.top = `${parseFloat(style.top) + (rootRect.top - tooltipRect.top)}px`;
                }
            };

            const startTimer = (fn: () => void) => {
                timer = window.setTimeout(() => {
                    fn();
                    timer = -1;
                }, 250);
            };

            const cancelTimer = () => {
                if (timer >= 0) {
                    clearTimeout(timer);
                    timer = -1;
                }
            };

            const enter = () => {
                cancelTimer();

                if (style.display === 'inline-block') {
                    activate();
                } else {
                    startTimer(() => activate());
                }
            };

            const leave = () => {
                cancelTimer();

                if (style.display === 'inline-block') {
                    startTimer(() => {
                        style.display = 'none';
                    });
                }
            };

            target.dom.addEventListener('pointerenter', enter);
            target.dom.addEventListener('pointerleave', leave);

            target.on('destroy', () => {
                this.unregister(target);
            });

            // keep our own dom reference: pcui nulls target.dom before firing
            // 'destroy', so unregister cannot read it from the target
            targets.set(target, { dom: target.dom, enter, leave });
        };

        this.unregister = (target: Element) => {
            const value = targets.get(target);
            if (value) {
                value.dom.removeEventListener('pointerenter', value.enter);
                value.dom.removeEventListener('pointerleave', value.leave);
                targets.delete(target);
            }
        };

        this.destroy = () => {
            for (const target of targets.keys()) {
                this.unregister(target);
            }
        };
    }
}

export { Tooltips };
