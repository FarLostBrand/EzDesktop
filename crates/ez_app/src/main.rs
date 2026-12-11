use ez_files::{DraggedEntry, EzClipboard, FilesTabView};
use ez_theme::{EzTheme, ThemeMode};
use gpui::{
    div, prelude::*, px, size, App, Application, Bounds, Context, CursorStyle, ElementId, Entity,
    KeyDownEvent, MouseButton, Render, ResizeEdge, SharedString, TitlebarOptions, Window,
    WindowBounds, WindowControls, WindowDecorations, WindowOptions,
};

/// Available module types that can be opened as workspace tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabKind {
    Files,
    AppLauncher,
    WebApps,
}

impl TabKind {
    /// Display title shown in the tab strip and drawer.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::AppLauncher => "Apps",
            Self::WebApps => "WebApps",
        }
    }

    /// Short category tag rendered in the tab-type drawer.
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Files => "DIR",
            Self::AppLauncher => "APP",
            Self::WebApps => "WEB",
        }
    }
}

/// Active view entity bound to a workspace tab.
pub enum TabContent {
    Files(Entity<FilesTabView>),
    Placeholder(SharedString),
}

/// State for a single open workspace tab.
pub struct WorkspaceTab {
    pub id: usize,
    pub kind: TabKind,
    pub title: SharedString,
    pub pinned: bool,
    pub content: TabContent,
}

/// Drag payload carrying the source tab ID during tab reordering.
#[derive(Clone)]
struct TabDragPayload {
    tab_id: usize,
}

/// Floating preview rendered while dragging a tab.
struct TabDragGhost {
    title: SharedString,
}

impl Render for TabDragGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>();
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.accent)
            .text_xs()
            .text_color(theme.text_primary)
            .child(self.title.clone())
    }
}

/// Root application shell managing tabs, theme switching, and window chrome.
pub struct EzDesktopApp {
    tabs: Vec<WorkspaceTab>,
    active_tab_id: usize,
    next_tab_id: usize,
    tab_drawer_open: bool,
}

impl EzDesktopApp {
    /// Initializes the workspace with a default Files tab.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let files_entity = cx.new(FilesTabView::new);
        Self {
            tabs: vec![WorkspaceTab {
                id: 1,
                kind: TabKind::Files,
                title: "Files".into(),
                pinned: false,
                content: TabContent::Files(files_entity),
            }],
            active_tab_id: 1,
            next_tab_id: 2,
            tab_drawer_open: false,
        }
    }

    /// Focuses the currently active tab's view after switching or closing tabs.
    fn focus_active_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == self.active_tab_id) {
            if let TabContent::Files(files_view) = &tab.content {
                files_view.update(cx, |view, cx| view.focus_tab(window, cx));
            }
        }
    }

    /// Opens a new tab of the given kind and switches focus to it.
    fn open_tab(&mut self, kind: TabKind, cx: &mut Context<Self>) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;

        let content = match kind {
            TabKind::Files => TabContent::Files(cx.new(FilesTabView::new)),
            TabKind::AppLauncher => TabContent::Placeholder("App Launcher — Coming Soon".into()),
            TabKind::WebApps => TabContent::Placeholder("WebApps — Coming Soon".into()),
        };

        self.tabs.push(WorkspaceTab {
            id,
            kind,
            title: kind.label().into(),
            pinned: false,
            content,
        });

        self.active_tab_id = id;
        self.tab_drawer_open = false;
        cx.notify();
    }

    /// Closes an unpinned tab if more than one tab remains open.
    fn close_tab(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
            if tab.pinned || self.tabs.len() <= 1 {
                return;
            }
        }

        if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
            self.tabs.remove(idx);

            // Falls back to an adjacent tab if the active tab was closed.
            if self.active_tab_id == id {
                let fallback = idx.saturating_sub(1).min(self.tabs.len() - 1);
                self.active_tab_id = self.tabs[fallback].id;
                self.focus_active_tab(window, cx);
            }
            cx.notify();
        }
    }

    /// Cycles forward or backward through open workspace tabs.
    fn cycle_tab(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        if let Some(cur_idx) = self.tabs.iter().position(|t| t.id == self.active_tab_id) {
            let len = self.tabs.len();
            let next_idx = if reverse {
                (cur_idx + len - 1) % len
            } else {
                (cur_idx + 1) % len
            };
            self.active_tab_id = self.tabs[next_idx].id;
            self.focus_active_tab(window, cx);
            cx.notify();
        }
    }

    /// Toggles pin status on a tab and keeps pinned tabs grouped on the left.
    fn toggle_pin_tab(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
            self.tabs[idx].pinned = !self.tabs[idx].pinned;
            self.tabs.sort_by_key(|t| !t.pinned);
            cx.notify();
        }
    }

    /// Reorders a dragged tab onto a target tab within the same pin group.
    fn move_tab(&mut self, dragged_id: usize, target_id: usize, cx: &mut Context<Self>) {
        if dragged_id == target_id {
            return;
        }

        let Some(from_idx) = self.tabs.iter().position(|t| t.id == dragged_id) else {
            return;
        };
        let Some(to_idx) = self.tabs.iter().position(|t| t.id == target_id) else {
            return;
        };

        // Prevents mixing pinned and unpinned tabs.
        if self.tabs[from_idx].pinned != self.tabs[to_idx].pinned {
            return;
        }

        let tab = self.tabs.remove(from_idx);
        self.tabs.insert(to_idx, tab);
        cx.notify();
    }

    /// Switches between Atom One Dark and Atom One Light themes.
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next_mode = match cx.global::<EzTheme>().mode {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        };
        cx.set_global(EzTheme::from_mode(next_mode));
        cx.notify();
    }

    /// Handles workspace-level hotkeys (`Ctrl+B`, `Ctrl+T`, `Ctrl+W`, `Ctrl+Tab`, `Ctrl+Shift+L`, `Ctrl+M`, `F11`).
    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;

        if key == "f11" || (alt && key == "enter") {
            window.zoom_window();
            return;
        }

        if ctrl {
            match key {
                "b" => {
                    self.tab_drawer_open = !self.tab_drawer_open;
                    cx.notify();
                }
                "t" => {
                    self.open_tab(TabKind::Files, cx);
                }
                "w" => {
                    self.close_tab(self.active_tab_id, window, cx);
                }
                "tab" => {
                    self.cycle_tab(shift, window, cx);
                }
                "l" if shift => {
                    self.toggle_theme(cx);
                }
                "m" => {
                    window.minimize_window();
                }
                _ => {}
            }
        }
    }

    /// Renders the integrated Obsidian-style CSD titlebar and tab strip.
    fn render_titlebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // *===== Titlebar Settings =====*
        let theme = cx.global::<EzTheme>().clone();
        let controls: WindowControls = window.window_controls();
        let is_maximized = window.is_maximized();

        div()
            .id("obsidian-titlebar")
            .w_full()
            .h(px(38.0))
            .bg(theme.bg_panel)
            .border_b_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .gap_1()
            // *===== Left Tab Strip =====*
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h_full()
                    .overflow_hidden()
                    // Tab-type drawer button.
                    .child(
                        div()
                            .id("tab-types-btn")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if self.tab_drawer_open {
                                theme.bg_active
                            } else {
                                theme.bg_panel
                            })
                            .hover(|s| s.bg(theme.bg_hover))
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.accent)
                            .child("▤")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tab_drawer_open = !this.tab_drawer_open;
                                cx.notify();
                            })),
                    )
                    // Open tabs.
                    .children(self.tabs.iter().map(|tab| {
                        let tab_id = tab.id;
                        let is_active = tab.id == self.active_tab_id;
                        let is_pinned = tab.pinned;
                        let is_files_tab = tab.kind == TabKind::Files;
                        let title = tab.title.clone();
                        let drag_title = title.clone();
                        let file_drop_bg = theme.bg_active;
                        let file_drop_border = theme.accent;

                        div()
                            .id(ElementId::Name(format!("tab-{tab_id}").into()))
                            .group("tab-item")
                            .h(px(28.0))
                            .px_2p5()
                            .rounded_t_md()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .bg(if is_active {
                                theme.bg_base
                            } else {
                                theme.bg_panel
                            })
                            .border_1()
                            .border_color(if is_active {
                                theme.border_subtle
                            } else {
                                gpui::transparent_black()
                            })
                            .hover(|s| {
                                if is_active {
                                    s
                                } else {
                                    s.bg(theme.bg_hover)
                                }
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.active_tab_id = tab_id;
                                this.focus_active_tab(window, cx);
                                cx.notify();
                            }))
                            .on_drag(TabDragPayload { tab_id }, move |_, _, _, cx| {
                                cx.new(|_| TabDragGhost {
                                    title: drag_title.clone(),
                                })
                            })
                            .drag_over::<TabDragPayload>(move |style, _, _, _| {
                                style.border_l_2().border_color(theme.accent)
                            })
                            .on_drop(cx.listener(
                                move |this, payload: &TabDragPayload, _, cx| {
                                    this.move_tab(payload.tab_id, tab_id, cx);
                                },
                            ))
                            // Highlights Files tabs and moves dragged entries into their active folder on drop.
                            .when(is_files_tab, |el| {
                                el.drag_over::<DraggedEntry>(move |style, _, _, _| {
                                    style
                                        .bg(file_drop_bg)
                                        .border_1()
                                        .border_color(file_drop_border)
                                })
                                .on_drop(cx.listener(
                                    move |this, dragged: &DraggedEntry, window, cx| {
                                        if let Some(target_tab) =
                                            this.tabs.iter().find(|t| t.id == tab_id)
                                        {
                                            if let TabContent::Files(files_view) =
                                                &target_tab.content
                                            {
                                                files_view.update(cx, |view, cx| {
                                                    view.accept_external_drop(&dragged.path, cx);
                                                });
                                                this.active_tab_id = tab_id;
                                                this.focus_active_tab(window, cx);
                                                cx.notify();
                                            }
                                        }
                                    },
                                ))
                            })
                            // Tab title.
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(if is_active {
                                        gpui::FontWeight::MEDIUM
                                    } else {
                                        gpui::FontWeight::NORMAL
                                    })
                                    .text_color(if is_active {
                                        theme.text_primary
                                    } else {
                                        theme.text_secondary
                                    })
                                    .child(title),
                            )
                            // Pin button.
                            .child(
                                div()
                                    .id(ElementId::Name(format!("pin-{tab_id}").into()))
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .text_color(if is_pinned {
                                        theme.warning
                                    } else {
                                        theme.text_muted
                                    })
                                    .hover(|s| s.bg(theme.bg_active).text_color(theme.text_primary))
                                    .child(if is_pinned { "●" } else { "○" })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_pin_tab(tab_id, cx);
                                    })),
                            )
                            // Close button.
                            .when(!is_pinned, |el| {
                                el.child(
                                    div()
                                        .id(ElementId::Name(format!("close-{tab_id}").into()))
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .hover(|s| {
                                            s.bg(theme.danger).text_color(theme.bg_base)
                                        })
                                        .child("×")
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_tab(tab_id, window, cx);
                                        })),
                                )
                            })
                    }))
                    // New tab button.
                    .child(
                        div()
                            .id("new-tab-plus")
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(theme.text_secondary)
                            .hover(|s| s.bg(theme.bg_hover).text_color(theme.text_primary))
                            .child("+")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_tab(TabKind::Files, cx);
                            })),
                    ),
            )
            // *===== Window Drag Region =====*
            .child(
                div()
                    .id("titlebar-drag-region")
                    .flex_1()
                    .h_full()
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        window.start_window_move();
                    })
                    .on_click(|event, window, _| {
                        if event.click_count() == 2 {
                            window.zoom_window();
                        }
                    }),
            )
            // *===== Right Controls =====*
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    // Theme switcher.
                    .child(
                        div()
                            .id("theme-toggle-btn")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(theme.text_secondary)
                            .hover(|s| s.bg(theme.bg_hover).text_color(theme.text_primary))
                            .child(match theme.mode {
                                ThemeMode::Dark => "☀ Light",
                                ThemeMode::Light => "☾ Dark",
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_theme(cx);
                            })),
                    )
                    // Minimize button.
                    .when(controls.minimize, |el| {
                        el.child(
                            div()
                                .id("win-min")
                                .w(px(26.0))
                                .h(px(24.0))
                                .rounded_sm()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .hover(|s| s.bg(theme.bg_hover))
                                .child("—")
                                .on_click(|_, window, _| window.minimize_window()),
                        )
                    })
                    // Maximize button.
                    .when(controls.maximize, |el| {
                        el.child(
                            div()
                                .id("win-max")
                                .w(px(26.0))
                                .h(px(24.0))
                                .rounded_sm()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .hover(|s| s.bg(theme.bg_hover))
                                .child(if is_maximized { "❐" } else { "□" })
                                .on_click(|_, window, _| window.zoom_window()),
                        )
                    })
                    // Close button.
                    .child(
                        div()
                            .id("win-close")
                            .w(px(26.0))
                            .h(px(24.0))
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(theme.text_secondary)
                            .hover(|s| s.bg(theme.danger).text_color(theme.bg_base))
                            .child("✕")
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            )
    }

    /// Renders the collapsible left sidebar listing available tab types.
    fn render_tab_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let tab_types = [TabKind::Files, TabKind::AppLauncher, TabKind::WebApps];

        div()
            .id("tab-type-drawer")
            .w(px(190.0))
            .h_full()
            .bg(theme.bg_panel)
            .border_r_1()
            .border_color(theme.border)
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            // Drawer header.
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted)
                    .child("OPEN NEW TAB")
                    .child("Ctrl+B"),
            )
            // Tab type entries.
            .children(tab_types.into_iter().map(|kind| {
                div()
                    .id(ElementId::Name(format!("drawer-{:?}", kind).into()))
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .hover(|s| s.bg(theme.bg_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_tab(kind, cx);
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_primary)
                            .child(kind.label()),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.bg_elevated)
                            .text_xs()
                            .text_color(theme.accent)
                            .child(kind.badge()),
                    )
            }))
    }

    /// Renders 5px edge and 10px corner hit-strips for client-side Wayland window resizing.
    fn render_window_resize_handles(&self) -> impl IntoElement {
        let edge_px = px(5.0);
        let corner_px = px(10.0);

        div()
            .id("window-resize-layer")
            .size_full()
            .absolute()
            .top_0()
            .left_0()
            // Top edge.
            .child(
                div()
                    .id("resize-top")
                    .absolute()
                    .top_0()
                    .left(corner_px)
                    .right(corner_px)
                    .h(edge_px)
                    .cursor(CursorStyle::ResizeUpDown)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Top);
                    }),
            )
            // Bottom edge.
            .child(
                div()
                    .id("resize-bottom")
                    .absolute()
                    .bottom_0()
                    .left(corner_px)
                    .right(corner_px)
                    .h(edge_px)
                    .cursor(CursorStyle::ResizeUpDown)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Bottom);
                    }),
            )
            // Left edge.
            .child(
                div()
                    .id("resize-left")
                    .absolute()
                    .left_0()
                    .top(corner_px)
                    .bottom(corner_px)
                    .w(edge_px)
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Left);
                    }),
            )
            // Right edge.
            .child(
                div()
                    .id("resize-right")
                    .absolute()
                    .right_0()
                    .top(corner_px)
                    .bottom(corner_px)
                    .w(edge_px)
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::Right);
                    }),
            )
            // Top-Left corner.
            .child(
                div()
                    .id("resize-top-left")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(corner_px)
                    .h(corner_px)
                    .cursor(CursorStyle::ResizeUpLeftDownRight)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::TopLeft);
                    }),
            )
            // Top-Right corner.
            .child(
                div()
                    .id("resize-top-right")
                    .absolute()
                    .top_0()
                    .right_0()
                    .w(corner_px)
                    .h(corner_px)
                    .cursor(CursorStyle::ResizeUpRightDownLeft)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::TopRight);
                    }),
            )
            // Bottom-Left corner.
            .child(
                div()
                    .id("resize-bottom-left")
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w(corner_px)
                    .h(corner_px)
                    .cursor(CursorStyle::ResizeUpRightDownLeft)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::BottomLeft);
                    }),
            )
            // Bottom-Right corner.
            .child(
                div()
                    .id("resize-bottom-right")
                    .absolute()
                    .bottom_0()
                    .right_0()
                    .w(corner_px)
                    .h(corner_px)
                    .cursor(CursorStyle::ResizeUpLeftDownRight)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(ResizeEdge::BottomRight);
                    }),
            )
    }
}

impl Render for EzDesktopApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let active_tab = self.tabs.iter().find(|t| t.id == self.active_tab_id);

        div()
            .id("ez-desktop-root")
            .relative()
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .bg(theme.bg_base)
            .text_color(theme.text_primary)
            .flex()
            .flex_col()
            // !===== Titlebar =====!
            .child(self.render_titlebar(window, cx))
            // !===== Workspace Content =====!
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .when(self.tab_drawer_open, |el| {
                        el.child(self.render_tab_drawer(cx))
                    })
                    .child(match active_tab {
                        Some(tab) => match &tab.content {
                            TabContent::Files(view) => view.clone().into_any_element(),
                            TabContent::Placeholder(msg) => div()
                                .flex_1()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_sm()
                                .text_color(theme.text_secondary)
                                .child(msg.clone())
                                .into_any_element(),
                        },
                        None => div().into_any_element(),
                    }),
            )
            // !===== CSD Window Resize Edges =====!
            .child(self.render_window_resize_handles())
    }
}

fn main() {
    // *===== Application Lifecycle =====*
    Application::new().run(|cx: &mut App| {
        // Initializes the Atom One Dark theme global and cross-tab clipboard.
        ez_theme::init(cx);
        cx.set_global(EzClipboard::default());

        // *===== Setup Window =====*
        let bounds = Bounds::centered(None, size(px(1380.0), px(860.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_decorations: Some(WindowDecorations::Client),
                titlebar: Some(TitlebarOptions {
                    title: Some("EzDesktop".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            },
            |_, cx| cx.new(EzDesktopApp::new),
        )
        .expect("Failed to open EzDesktop window");

        cx.activate(true);
    });
}
