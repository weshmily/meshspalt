import { Container } from '@playcanvas/pcui';
import type { Mat4 } from 'playcanvas';

import type { Events } from '../events';
import type { ExportSettings } from '../export-settings';
import type { ImportGroup } from '../import-analysis';
import type { BlobReadSource } from '../io';

import { BottomToolbar } from './bottom-toolbar';
import { CameraInfoOverlay } from './camera-info-overlay';
import { ClipboardMenu } from './clipboard-menu';
import { DataPanel } from './data-panel';
import { ExportPopup } from './export-popup';
import { ImageSettingsDialog } from './image-settings-dialog';
import { ImportReviewDialog } from './import-review-dialog';
import { i18n } from './localization';
import { Menu } from './menu';
import { ModeToolbar } from './mode-toolbar';
import { OverdrawLegend } from './overdraw-legend';
import { OverlaysPanel } from './overlays-panel';
import { PerfOverlay } from './perf-overlay';
import logo from './playcanvas-logo.png';
import type { ShowOptions } from './popup';
import { Popup } from './popup';
import { Progress } from './progress';
import { PublishSettingsDialog } from './publish-settings-dialog';
import { RenderWindow } from './render-window';
import { RightToolbar } from './right-toolbar';
import { ScenePanel } from './scene-panel';
import { SettingsPanel } from './settings-panel';
import { Spinner } from './spinner';
import { StatusBar } from './status-bar';
import { ThirdsOverlay } from './thirds-overlay';
import { TimelinePanel } from './timeline-panel';
import { Tooltips } from './tooltips';
import { VideoSettingsDialog } from './video-settings-dialog';
import { ViewCube } from './view-cube';

// ts compiler and vscode find this type, but eslint does not
type FilePickerAcceptType = unknown;

class EditorUI {
    appContainer: Container;
    topContainer: Container;
    canvasContainer: Container;
    annotationContainer: Container;
    toolsContainer: Container;
    canvas: HTMLCanvasElement;
    popup: Popup;
    tooltips: Tooltips;

    constructor(events: Events, container: HTMLElement = document.body) {
        // favicon（源码级集成到 MeshSplat 时由宿主页面自己管理 favicon）
        if (container === document.body) {
            const link = document.createElement('link');
            link.rel = 'icon';
            link.href = logo;
            document.head.appendChild(link);
        }

        // app
        const appContainer = new Container({
            id: 'app-container'
        });

        // editor
        const editorContainer = new Container({
            id: 'editor-container'
        });

        // tooltips container
        const tooltipsContainer = new Container({
            id: 'tooltips-container'
        });

        // top container
        const topContainer = new Container({
            id: 'top-container'
        });

        // canvas
        const canvas = document.createElement('canvas');
        canvas.id = 'canvas';

        // canvas container
        const canvasContainer = new Container({
            id: 'canvas-container'
        });

        // world-space annotations paint above the canvas but below all editor
        // chrome, so panels and toolbars naturally occlude them
        const annotationContainer = new Container({
            id: 'annotation-container'
        });

        // tools container
        const toolsContainer = new Container({
            id: 'tools-container'
        });

        // tooltips
        const tooltips = new Tooltips();
        tooltipsContainer.append(tooltips);

        // bottom toolbar
        // shared right-click copy/paste menu for panel sections
        const clipboardMenu = new ClipboardMenu();
        const scenePanel = new ScenePanel(events, tooltips, clipboardMenu);
        const settingsPanel = new SettingsPanel(events, tooltips);
        const overlaysPanel = new OverlaysPanel(events, tooltips);
        const bottomToolbar = new BottomToolbar(events, tooltips);
        const rightToolbar = new RightToolbar(events, tooltips);
        const modeToolbar = new ModeToolbar(events, tooltips);
        const menu = new Menu(events);
        const cameraInfoOverlay = new CameraInfoOverlay(events, tooltips);
        const perfOverlay = new PerfOverlay(events);
        const overdrawLegend = new OverdrawLegend(events);

        canvasContainer.dom.appendChild(canvas);
        canvasContainer.append(new ThirdsOverlay(events));
        canvasContainer.append(annotationContainer);
        canvasContainer.append(cameraInfoOverlay);
        canvasContainer.append(perfOverlay);
        canvasContainer.append(overdrawLegend);
        canvasContainer.append(toolsContainer);
        canvasContainer.append(scenePanel);
        canvasContainer.append(bottomToolbar);
        canvasContainer.append(rightToolbar);
        canvasContainer.append(modeToolbar);
        // 源码级集成：宿主在顶栏提供了 #ss-menu-slot，则把 SuperSplat 菜单栏合并进宿主顶栏；
        // 否则（单独运行兜底）仍挂在视口左上角。
        // 用 replaceChildren 而不是 appendChild：开发期 HMR / 视口重试重新挂载编辑器时，
        // 顶栏槽位里可能还留着上一个编辑器实例的 #menu，直接替换避免出现两组菜单。
        const menuHost = document.getElementById('ss-menu-slot');
        if (menuHost) {
            menuHost.replaceChildren(menu.dom);
        } else {
            canvasContainer.append(menu);
        }

        // the option popups come after the toolbars so their select dropdowns,
        // which can extend past the panel bounds, paint above them
        canvasContainer.append(settingsPanel);
        canvasContainer.append(overlaysPanel);
        canvasContainer.append(new RenderWindow(events));

        // view axes container
        const viewCube = new ViewCube(events);
        canvasContainer.append(viewCube);
        events.on('prerender', (cameraMatrix: Mat4) => {
            viewCube.update(cameraMatrix);
        });

        // main container
        const mainContainer = new Container({
            id: 'main-container'
        });

        const timelinePanel = new TimelinePanel(events, tooltips);
        const dataPanel = new DataPanel(events, tooltips);
        const statusBar = new StatusBar(events, tooltips);

        timelinePanel.hidden = true;

        mainContainer.append(canvasContainer);
        mainContainer.append(timelinePanel);
        mainContainer.append(dataPanel);
        mainContainer.append(statusBar);

        // Wire up status bar panel toggles
        events.on('statusBar.panelChanged', (panel: string | null) => {
            timelinePanel.hidden = panel !== 'timeline';
            dataPanel.hidden = panel !== 'splatData';
        });

        editorContainer.append(mainContainer);

        // message popup
        const popup = new Popup(tooltips);

        // export popup
        const exportPopup = new ExportPopup(events);

        // publish settings
        const publishSettingsDialog = new PublishSettingsDialog(events);

        // image settings
        const imageSettingsDialog = new ImageSettingsDialog(events);

        // video settings
        const videoSettingsDialog = new VideoSettingsDialog(events);

        // review of a mixed set of picked or dropped files
        const importReviewDialog = new ImportReviewDialog();

        topContainer.append(popup);
        topContainer.append(exportPopup);
        topContainer.append(publishSettingsDialog);
        topContainer.append(imageSettingsDialog);
        topContainer.append(videoSettingsDialog);
        topContainer.append(importReviewDialog);
        topContainer.append(clipboardMenu);

        appContainer.append(editorContainer);
        appContainer.append(topContainer);
        appContainer.append(tooltipsContainer);

        this.appContainer = appContainer;
        this.topContainer = topContainer;
        this.canvasContainer = canvasContainer;
        this.annotationContainer = annotationContainer;
        this.toolsContainer = toolsContainer;
        this.canvas = canvas;
        this.popup = popup;
        this.tooltips = tooltips;

        // 源码级集成：挂到宿主视口容器（#ss-host），不再是独立 iframe 的 document.body
        container.appendChild(appContainer.dom);
        container.setAttribute('tabIndex', '-1');
        // 集成到宿主视口后按「视口宽度」决定是否折叠菜单（而不是整个窗口宽度）
        if (container.clientWidth > 0 && container.clientWidth < 600) {
            appContainer.dom.classList.add('collapsed');
        }

        // don't let pointer-clicked buttons keep focus (which would swallow
        // control keys like Space from the global shortcuts). keyboard
        // activation (e.detail === 0) keeps focus for tab navigation, and
        // modals keep focus inside so their shortcut blocking stays intact
        // 只处理 SuperSplat 自己容器内的点击，别影响宿主任务列表/按钮的焦点行为
        appContainer.dom.addEventListener('click', (e) => {
            if (e.detail === 0) return;
            const button = (e.target as Element)?.closest?.('button');
            if (button && button === document.activeElement && !button.closest('.blocks-shortcuts')) {
                button.blur();
            }
        });

        events.function('show.exportPopup', (exportType, splatNames: string[], settings?: ExportSettings) => {
            return exportPopup.show(exportType, splatNames, settings);
        });

        events.function(
            'show.savePopup',
            (filename: string, directory?: FileSystemDirectoryHandle, source?: BlobReadSource) => {
                return exportPopup.show('ssproj', [filename], { directory }, source);
            }
        );

        events.function('show.publishSettingsDialog', async () => {
            // show popup if user isn't logged in
            const userStatus = await events.invoke('publish.userStatus');
            if (!userStatus) {
                await events.invoke('showPopup', {
                    type: 'error',
                    header: i18n.t('popup.error'),
                    message: i18n.t('popup.publish.please-log-in')
                });
                return false;
            }

            // get user publish settings
            const publishSettings = await publishSettingsDialog.show(userStatus);

            // do publish
            if (publishSettings) {
                await events.invoke('scene.publish', publishSettings);
            }
        });

        events.function('show.importReview', (groups: ImportGroup[]) => {
            return importReviewDialog.show(groups);
        });

        events.function('show.imageSettingsDialog', async () => {
            const imageSettings = await imageSettingsDialog.show();

            if (imageSettings) {
                try {
                    let writable;
                    let fileHandle: FileSystemFileHandle | undefined;

                    const imageFileTypes: Record<
                        string,
                        {
                            description: string;
                            accept: Record<`${string}/${string}`, `.${string}`[]>;
                            extension: string;
                        }
                    > = {
                        png: { description: 'PNG Image', accept: { 'image/png': ['.png'] }, extension: '.png' },
                        jpeg: {
                            description: 'JPEG Image',
                            accept: { 'image/jpeg': ['.jpg', '.jpeg'] },
                            extension: '.jpg'
                        },
                        webp: { description: 'WebP Image', accept: { 'image/webp': ['.webp'] }, extension: '.webp' }
                    };
                    const imageFileType = imageFileTypes[imageSettings.format];

                    if (window.showSaveFilePicker) {
                        fileHandle = await window.showSaveFilePicker({
                            id: 'SuperSplatImageFileExport',
                            types: [
                                {
                                    description: imageFileType.description,
                                    accept: imageFileType.accept
                                }
                            ],
                            suggestedName: `${events.invoke('render.baseFilename')}${imageFileType.extension}`
                        });

                        writable = await fileHandle.createWritable();
                    }

                    const result = await events.invoke('render.image', imageSettings, writable);

                    // if the render failed, remove the empty file left on disk
                    if (result === false && fileHandle?.remove) {
                        await fileHandle.remove();
                    }
                } catch (error) {
                    if (error instanceof DOMException && error.name === 'AbortError') {
                        // user cancelled save dialog
                        return;
                    }

                    await events.invoke('showPopup', {
                        type: 'error',
                        header: i18n.t('panel.render.failed'),
                        message: `'${error.message ?? error}'`
                    });
                }
            }
        });

        events.function('show.videoSettingsDialog', async () => {
            const videoSettings = await videoSettingsDialog.show();

            if (videoSettings?.format === 'png-sequence') {
                try {
                    const directory = await window.showDirectoryPicker({
                        id: 'SuperSplatPngSequence',
                        mode: 'readwrite'
                    });
                    await events.invoke('render.sequence', videoSettings, directory);
                } catch (error) {
                    if (error instanceof DOMException && error.name === 'AbortError') {
                        // user cancelled the folder picker
                        return;
                    }

                    await events.invoke('showPopup', {
                        type: 'error',
                        header: i18n.t('panel.render.failed'),
                        message: `'${error.message ?? error}'`
                    });
                }
            } else if (videoSettings) {
                try {
                    // Determine file extension and mime type based on format
                    let fileExtension: string;
                    let filePickerTypes: FilePickerAcceptType[];

                    // Codec name mapping for display
                    const codecNames: Record<string, string> = {
                        h264: 'H.264',
                        h265: 'H.265',
                        vp9: 'VP9',
                        av1: 'AV1'
                    };
                    const codecName = codecNames[videoSettings.codec] || videoSettings.codec.toUpperCase();

                    if (videoSettings.format === 'webm') {
                        fileExtension = '.webm';
                        filePickerTypes = [
                            {
                                description: `WebM Video (${codecName})`,
                                accept: { 'video/webm': ['.webm'] }
                            }
                        ];
                    } else if (videoSettings.format === 'mov') {
                        fileExtension = '.mov';
                        filePickerTypes = [
                            {
                                description: `MOV Video (${codecName})`,
                                accept: { 'video/quicktime': ['.mov'] }
                            }
                        ];
                    } else if (videoSettings.format === 'mkv') {
                        fileExtension = '.mkv';
                        filePickerTypes = [
                            {
                                description: `MKV Video (${codecName})`,
                                accept: { 'video/x-matroska': ['.mkv'] }
                            }
                        ];
                    } else {
                        fileExtension = '.mp4';
                        filePickerTypes = [
                            {
                                description: `MP4 Video (${codecName})`,
                                accept: { 'video/mp4': ['.mp4'] }
                            }
                        ];
                    }

                    const suggested = `${events.invoke('render.baseFilename')}${fileExtension}`;

                    let writable;
                    let fileHandle: FileSystemFileHandle | undefined;

                    if (window.showSaveFilePicker) {
                        fileHandle = await window.showSaveFilePicker({
                            id: 'SuperSplatVideoFileExport',
                            types: filePickerTypes,
                            suggestedName: suggested
                        });

                        writable = await fileHandle.createWritable();
                    }

                    const result = await events.invoke('render.video', videoSettings, writable);

                    // if the render was cancelled, remove the empty file left on disk
                    if (result === false && fileHandle?.remove) {
                        await fileHandle.remove();
                    }
                } catch (error) {
                    if (error instanceof DOMException && error.name === 'AbortError') {
                        // user cancelled save dialog
                        return;
                    }

                    await events.invoke('showPopup', {
                        type: 'error',
                        header: i18n.t('panel.render.failed'),
                        message: `'${error.message ?? error}'`
                    });
                }
            }
        });

        events.function('showPopup', (options: ShowOptions) => {
            return this.popup.show(options);
        });

        // spinner with reference counting to handle nested operations
        const spinner = new Spinner();
        topContainer.append(spinner);

        let spinnerCount = 0;

        events.on('startSpinner', () => {
            spinnerCount++;
            if (spinnerCount === 1) {
                spinner.hidden = false;
            }
        });

        events.on('stopSpinner', () => {
            spinnerCount = Math.max(0, spinnerCount - 1);
            if (spinnerCount === 0) {
                spinner.hidden = true;
            }
        });

        // progress

        const progress = new Progress();

        topContainer.append(progress);

        events.on('progressStart', (header: string, cancellable?: boolean) => {
            progress.hidden = false;
            progress.setHeader(header);
            progress.setText('');
            progress.setProgress(0);
            progress.showCancelButton(!!cancellable);
            progress.onCancel = cancellable ? () => events.fire('progressCancel') : null;
        });

        events.on('progressUpdate', (options: { text?: string; progress?: number }) => {
            if (options.text !== undefined) {
                progress.setText(options.text);
            }
            if (options.progress !== undefined) {
                progress.setProgress(options.progress);
            }
        });

        events.on('progressEnd', () => {
            progress.hidden = true;
            progress.showCancelButton(false);
            progress.onCancel = null;
        });

        // initialize canvas to correct size before creating graphics device etc
        const pixelRatio = window.devicePixelRatio;
        canvas.width = Math.ceil(canvasContainer.dom.offsetWidth * pixelRatio);
        canvas.height = Math.ceil(canvasContainer.dom.offsetHeight * pixelRatio);

        // 只拦截编辑器容器内的右键/手势，避免把宿主界面的右键菜单也一并禁掉
        ['contextmenu', 'gesturestart', 'gesturechange', 'gestureend'].forEach((event) => {
            appContainer.dom.addEventListener(
                event,
                (e) => {
                    e.preventDefault();
                },
                true
            );
        });

        // whenever the canvas container is clicked, set keyboard focus on the host container
        canvasContainer.dom.addEventListener(
            'pointerdown',
            (event: PointerEvent) => {
                // set focus on the host if user is busy pressing on the canvas or a child of the tools
                // element
                if (event.target === canvas || toolsContainer.dom.contains(event.target as Node)) {
                    container.focus();
                }
            },
            true
        );
    }
}

export { EditorUI };
