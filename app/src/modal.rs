// Copyright © 2016-2026 The SENTIENT Authors

//! The manager's dialogs: a dim layer over the whole window and a panel
//! centred in the page area (right of the menu, below the top bar), or in
//! the window when it does not fit there. Escape, the close button and a
//! click on the dim layer close it; the body scrolls between a fixed title
//! and the buttons the content draws at its bottom.

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, IconName, button::ButtonVariants as _, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;

/// What a page asks to show.
#[derive(Clone)]
pub struct Modal {
    pub title: SharedString,
    pub body: AnyView,
    pub width: f32,
    /// The icon before the title; None: the plain (i).
    pub icon: Option<gpui_kit::component::Icon>,
    /// Called once when it closes by Escape, the close button or the dim layer.
    pub on_close: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
}

/// Buttons along the open dialog's bottom edge, edge to edge under a line,
/// outside the scrolling body (the mockup's dialogs): a view of their own
/// that follows the body's state. Set after [`open`]; [`open`] and
/// [`close`] clear it.
#[derive(Default)]
pub struct ModalFooter(pub Option<AnyView>);

impl Global for ModalFooter {}

/// The open dialog holds a list: it takes the height it is allowed, its
/// body does not scroll, and only the list inside scrolls (the path bar,
/// headers and status above and below it stay put). Its width is at most
/// 70 % of the window. Set after [`open`], which clears it.
pub struct ModalList(pub bool);

impl Global for ModalList {}

pub fn set_list_body(cx: &mut App) {
    cx.set_global(ModalList(true));
    cx.refresh_windows();
}

/// The open dialog offers a full-screen button beside its close button
/// (All details, the terminal), and whether it is full screen now: it then
/// takes the whole window but a 16 px margin. Set after [`open`], which
/// clears it.
#[derive(Default, Clone, Copy)]
pub struct ModalFull {
    pub offered: bool,
    pub on: bool,
}

impl Global for ModalFull {}

pub fn offer_full_screen(cx: &mut App) {
    cx.set_global(ModalFull { offered: true, on: false });
    cx.refresh_windows();
}

/// The open dialog is full screen now.
pub fn full_screen(cx: &App) -> bool {
    cx.try_global::<ModalFull>().is_some_and(|f| f.offered && f.on)
}

fn toggle_full_screen(cx: &mut App) {
    let f = cx.try_global::<ModalFull>().copied().unwrap_or_default();
    cx.set_global(ModalFull { offered: f.offered, on: f.offered && !f.on });
    cx.refresh_windows();
}

/// Opt-in close rules for the open dialog (the terminal): a click on the
/// dim layer does nothing, and a guard runs before Escape or the close
/// button closes it (return false to keep it open, e.g. to ask first).
/// Set after [`open`], which clears it, so every other dialog keeps the
/// usual rules.
#[derive(Default, Clone)]
pub struct ModalGuard {
    pub keep_on_backdrop: bool,
    pub before_close: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App) -> bool>>,
}

impl Global for ModalGuard {}

pub fn set_guard(guard: ModalGuard, cx: &mut App) {
    cx.set_global(guard);
}

/// How tall a list dialog is at most (about ten rows of a folder list).
pub const LIST_DIALOG_H: f32 = 680.;

pub fn set_footer(view: AnyView, cx: &mut App) {
    cx.set_global(ModalFooter(Some(view)));
    cx.refresh_windows();
}

/// The open dialog's bottom bar goes (its next screen has none).
pub fn clear_footer(cx: &mut App) {
    cx.set_global(ModalFooter(None));
    cx.refresh_windows();
}

/// The one dialog open now (the manager draws it).
#[derive(Default)]
pub struct ModalSlot(pub Option<Modal>);

impl Global for ModalSlot {}

/// Widen or narrow the open dialog (it glides to the new width).
pub fn set_width(width: f32, cx: &mut App) {
    if let Some(m) = cx.try_global::<ModalSlot>().and_then(|s| s.0.clone()) {
        cx.set_global(ModalSlot(Some(Modal { width, ..m })));
        cx.refresh_windows();
    }
}

/// How many dialogs have been opened, and the last one whose opening the
/// layer has handled ([`layer`]): a dialog opening under a tooltip closes it.
#[derive(Default)]
struct ModalOpened {
    count: u64,
    seen: u64,
}

impl Global for ModalOpened {}

pub fn open(modal: Modal, cx: &mut App) {
    let count = cx.try_global::<ModalOpened>().map(|o| o.count).unwrap_or(0) + 1;
    let seen = cx.try_global::<ModalOpened>().map(|o| o.seen).unwrap_or(0);
    cx.set_global(ModalOpened { count, seen });
    cx.set_global(ModalFooter(None));
    cx.set_global(ModalList(false));
    cx.set_global(ModalFull::default());
    cx.set_global(ModalGuard::default());
    cx.set_global(ModalSlot(Some(modal)));
    cx.refresh_windows();
}

/// Change the open dialog's title (a job's result).
pub fn set_title(title: impl Into<SharedString>, cx: &mut App) {
    let title = title.into();
    let changed = cx.try_global::<ModalSlot>().and_then(|s| s.0.as_ref()).is_some_and(|m| m.title != title);
    if changed {
        if let Some(m) = cx.global_mut::<ModalSlot>().0.as_mut() {
            m.title = title;
        }
        cx.refresh_windows();
    }
}

/// Close without calling its on_close (the page closed it itself).
pub fn close(cx: &mut App) {
    if cx.try_global::<ModalSlot>().is_some_and(|s| s.0.is_some()) {
        cx.set_global(ModalFooter(None));
        cx.set_global(ModalGuard::default());
        cx.set_global(ModalSlot(None));
        cx.refresh_windows();
    }
}

/// Close it as the user did (Escape, ✕, the dim layer): calls on_close.
pub fn dismiss(window: &mut Window, cx: &mut App) {
    let guard = cx.try_global::<ModalGuard>().and_then(|g| g.before_close.clone());
    if guard.is_some_and(|f| !f(window, cx)) {
        return;
    }
    let closing = cx.try_global::<ModalSlot>().and_then(|s| s.0.clone());
    close(cx);
    if let Some(f) = closing.and_then(|m| m.on_close) {
        f(window, cx);
    }
}

/// The layer, or nothing. `page_left` and `page_top` are where the page
/// area starts (menu width, top bar height).
pub fn layer(window: &mut Window, cx: &mut App, page_left: f32, page_top: f32) -> Option<AnyElement> {
    let modal = cx.try_global::<ModalSlot>().and_then(|s| s.0.clone())?;
    // A tooltip shown when the dialog opened (the button that opened it,
    // under a pointer that has not moved) stays until the pointer moves.
    // Once the dialog is drawn over it, the same position is played as a
    // move: the button is covered then, and its tooltip closes.
    if let Some(o) = cx.try_global::<ModalOpened>().filter(|o| o.seen != o.count).map(|o| o.count) {
        if let Some(g) = cx.try_global::<ModalOpened>().map(|g| g.count) {
            cx.set_global(ModalOpened { count: g, seen: o });
        }
        window.on_next_frame(|w, cx| {
            let event = MouseMoveEvent { position: w.mouse_position(), pressed_button: None, modifiers: w.modifiers() };
            w.dispatch_event(PlatformInput::MouseMove(event), cx);
        });
    }
    let opened = cx.try_global::<ModalOpened>().map(|o| o.count).unwrap_or(0);
    let footer = cx.try_global::<ModalFooter>().and_then(|f| f.0.clone());
    let theme = cx.theme().clone();
    let vw = f32::from(window.viewport_size().width);
    let vh = f32::from(window.viewport_size().height);
    // A width change glides (260 ms), per dialog.
    let list = cx.try_global::<ModalList>().is_some_and(|l| l.0);
    let w = crate::ui::tween(SharedString::from(format!("modal-w-{}", modal.title)), modal.width, 260, window).min(vw - 32.);
    // A list dialog: at most 70 % of the window (never under 480 px while
    // the window allows it).
    let w = if list { w.min((vw * 0.7).max(480.)).min(vw - 32.) } else { w };
    // Full screen: the whole window but a margin.
    let full = cx.try_global::<ModalFull>().copied().unwrap_or_default();
    let w = if full.offered && full.on { vw - 32. } else { w };
    // Centre in the page area when the panel fits there, else in the window.
    let (area_left, area_w) = if vw - page_left >= w + 32. { (page_left, vw - page_left) } else { (0., vw) };
    let left = area_left + (area_w - w) / 2.;
    let max_h = (vh - page_top - 32.).max(240.);
    let top_space = page_top + 16.;
    let panel = v_flex()
        .id("modal-panel")
        .occlude()
        .w(px(w))
        .max_h(px(max_h))
        .when(list, |p| p.h(px(max_h.min(LIST_DIALOG_H))))
        .when(full.offered && full.on, |p| p.h(px(max_h)))
        .rounded(px(crate::ui::PANEL_RADIUS))
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .shadow_lg()
        // The layout test's gap check: only the dialog's own buttons.
        .child(crate::ui::layout_probe("modal"))
        .child(
            h_flex()
                .h(px(48.))
                .flex_shrink_0()
                .px_4()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .gap_2()
                .child(modal.icon.clone().unwrap_or_else(|| gpui_kit::component::Icon::new(IconName::Info)).size_4().text_color(theme.muted_foreground))
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(modal.title.clone()))
                .when(full.offered, |r| {
                    r.child(
                        crate::ui::button("modal-full")
                            .ghost()
                            
                            .icon(gpui_kit::component::Icon::new(if full.on { gpui_kit::assets::IconName::Minimize } else { gpui_kit::assets::IconName::Maximize }))
                            .tooltip(if full.on { t!("Leave full screen") } else { t!("Full screen") })
                            .on_click(|_, _, cx| toggle_full_screen(cx)),
                    )
                })
                .child(crate::ui::button("modal-close").ghost().icon(IconName::Close).on_click(|_, window, cx| dismiss(window, cx))),
        )
        .child({
            // 20 px around the body (the mockup's dialog); the probe lets the
            // layout test check nothing reaches into it.
            let body = div()
                .id("modal-body")
                .relative()
                .flex_1()
                .min_h_0()
                .when(list, |d| d.flex().flex_col())
                .px(px(20.))
                .pt(px(12.))
                .pb(px(16.))
                .child(crate::ui::layout_probe("dialog"))
                .child(modal.body.clone());
            // A list dialog: the body fills and the list inside scrolls (one
            // scroll area); any other scrolls itself, with the shared bar.
            // A dialog grows with its content: a wrapper's bar would collapse it.
            if list { body.into_any_element() } else { crate::ui::scroll_y(body).into_any_element() }
        })
        .when_some(footer, |p, f| p.child(div().flex_shrink_0().px(px(20.)).py(px(14.)).border_t_1().border_color(theme.border).child(f)));
    Some(
        div()
            .id("modal-layer")
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(if crate::theme::is_dark(cx) { 0.55 } else { 0.40 }))
            .on_click(|_, window, cx| {
                if !cx.try_global::<ModalGuard>().is_some_and(|g| g.keep_on_backdrop) {
                    dismiss(window, cx);
                }
            })
            .child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top_space))
                    .bottom(px(16.))
                    .w(px(w))
                    .flex()
                    .flex_col()
                    .justify_center()
                    // The dialog motion (180 ms, rising 8 px), played again
                    // for a dialog that replaces the open one.
                    .child(crate::ui::appear(panel.on_click(|_, _, cx| cx.stop_propagation()).relative(), ElementId::NamedInteger("modal-appear".into(), opened))),
            )
            .into_any_element(),
    )
}

/// A confirmation in the shared dialog: title, text, Cancel and the action.
/// Built like the toolkit's alert dialog, so callers read the same.
pub struct Alert {
    title: SharedString,
    text: SharedString,
    ok: SharedString,
    on_ok: Option<std::rc::Rc<dyn Fn(&ClickEvent, &mut Window, &mut App) -> bool>>,
    /// Cancel's label ("Stay").
    cancel: SharedString,
    /// A second outline action between Cancel and the action; it closes.
    secondary: Option<(SharedString, std::rc::Rc<dyn Fn(&mut Window, &mut App)>)>,
    /// No action button (only Cancel and the secondary one).
    no_ok: bool,
    /// A bullet list under the text.
    list: Vec<String>,
    /// Whether the action takes something away (a red button); when not
    /// set, it is read from the action's label.
    destructive: Option<bool>,
}

impl Alert {
    pub fn title(mut self, t: impl Into<SharedString>) -> Self {
        self.title = t.into();
        self
    }
    pub fn description(mut self, t: impl Into<SharedString>) -> Self {
        self.text = t.into();
        self
    }
    /// Cancel is always offered.
    pub fn confirm(self) -> Self {
        self
    }
    pub fn ok_text(mut self, t: impl Into<SharedString>) -> Self {
        self.ok = t.into();
        self
    }
    pub fn cancel_text(mut self, t: impl Into<SharedString>) -> Self {
        self.cancel = t.into();
        self
    }
    pub fn secondary(mut self, label: impl Into<SharedString>, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.secondary = Some((label.into(), std::rc::Rc::new(f)));
        self
    }
    pub fn list(mut self, items: Vec<String>) -> Self {
        self.list = items;
        self
    }
    /// The action takes something away (or not): its button is red.
    #[allow(dead_code)]
    pub fn destructive(mut self, yes: bool) -> Self {
        self.destructive = Some(yes);
        self
    }
    pub fn no_ok(mut self) -> Self {
        self.no_ok = true;
        self
    }
    /// Return true to close the dialog.
    pub fn on_ok(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) -> bool + 'static) -> Self {
        self.on_ok = Some(std::rc::Rc::new(f));
        self
    }
}

pub fn alert(window: &mut Window, cx: &mut App, build: impl FnOnce(Alert, &mut Window, &mut App) -> Alert) {
    let a = build(Alert { title: "".into(), text: "".into(), ok: t!("OK").into(), on_ok: None, cancel: t!("Cancel").into(), secondary: None, no_ok: false, list: Vec::new(), destructive: None }, window, cx);
    let title = a.title.clone();
    let view = cx.new(|_| AlertBody { a });
    open(Modal { title, body: view.into(), width: 480., icon: Some(gpui_kit::component::Icon::new(IconName::TriangleAlert)), on_close: None }, cx);
}

/// A dialog's buttons at the foot of its body: under a line from edge to
/// edge, as [`set_footer`]'s bar.
pub fn buttons(theme: &gpui_kit::component::Theme, row: impl IntoElement) -> Div {
    div().mx(px(-20.)).px(px(20.)).pt(px(14.)).border_t_1().border_color(theme.border).child(row)
}

/// A dialog's destructive action: a solid red fill with white text, as tall
/// as Cancel (the toolkit's danger variant is a pale tint that reads as
/// disabled).
pub fn danger_button(theme: &gpui_kit::component::Theme, id: &'static str, label: SharedString, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    crate::ui::solid_button(id, label, theme.danger, gpui_kit::white(), on_click)
}

/// [`danger_button`], or the same button off while something is missing
/// (the name to type, a choice).
pub fn danger_confirm(theme: &gpui_kit::component::Theme, id: &'static str, label: impl Into<SharedString>, on: bool, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    use gpui_kit::component::Disableable as _;
    if on {
        danger_button(theme, id, label.into(), on_click).into_any_element()
    } else {
        crate::ui::button(id).danger().label(label.into()).disabled(true).into_any_element()
    }
}

struct AlertBody {
    a: Alert,
}

impl Render for AlertBody {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        // Taking something away reads red; anything else is the primary action.
        let lower = self.a.ok.to_lowercase();
        // The label may be translated: its first word is compared with the
        // translated verbs too.
        let destructive = self.a.destructive.unwrap_or_else(|| {
            let verbs = [t!("Delete"), t!("Remove"), t!("Uninstall"), t!("Stop"), t!("Replace"), t!("Sign everyone out"), t!("Sign out")];
            ["delete", "remove", "uninstall", "stop", "replace", "sign everyone out", "sign out"].iter().any(|w| lower.starts_with(w))
                || verbs.iter().map(|v| v.to_lowercase()).any(|v| !v.is_empty() && lower.starts_with(&v))
        });
        let on_ok = self.a.on_ok.clone();
        let click = move |e: &ClickEvent, window: &mut Window, cx: &mut App| {
            let close_it = on_ok.as_ref().is_none_or(|f| f(e, window, cx));
            if close_it {
                close(cx);
            }
        };
        // The destructive action is the dialog's primary button: a solid red
        // fill with white text, as tall as Cancel (the toolkit's danger
        // variant is a pale tint that reads as disabled).
        let ok: AnyElement = if destructive {
            danger_button(&theme, "alert-ok", self.a.ok.clone(), click).into_any_element()
        } else {
            crate::ui::button("alert-ok").label(self.a.ok.clone()).primary().on_click(click).into_any_element()
        };
        v_flex()
            .gap_4()
            .child(div().text_sm().text_color(theme.muted_foreground).child(self.a.text.clone()))
            .when(!self.a.list.is_empty(), |c| {
                c.child(v_flex().gap_1().pl_2().children(self.a.list.iter().map(|l| h_flex().gap_2().items_start().text_sm().child("•").child(div().flex_1().min_w_0().child(l.clone())))))
            })
            .child(buttons(
                &theme,
                h_flex()
                    .gap(crate::ui::button_gap())
                    .justify_end()
                    .child(crate::ui::probed(crate::ui::button("alert-cancel").outline().label(self.a.cancel.clone()).on_click(|_, _, cx| close(cx))))
                    .when_some(self.a.secondary.clone(), |r, (label, f)| {
                        r.child(crate::ui::probed(crate::ui::button("alert-secondary").outline().label(label).on_click(move |_, window, cx| {
                            close(cx);
                            f(window, cx);
                        })))
                    })
                    .when(!self.a.no_ok, |r| r.child(crate::ui::probed(ok))),
            ))
    }
}
