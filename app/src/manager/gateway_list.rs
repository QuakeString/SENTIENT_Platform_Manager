// Copyright © 2016-2026 The SENTIENT Authors

//! Several gateways on one computer: the list the Gateway page opens with
//! when there is more than one, here and on a server, and Rename.

use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, h_flex, v_flex,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use sentient_installer_core::gateway::{self, Offer};
use sentient_installer_core::releases;

use crate::gateways::{Item, List};
use crate::ui::{self, Tone};

/// What the list asks its page for, each about one gateway (its id).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Act {
    Open(String),
    Update(String),
    /// One after the other.
    UpdateAll(Vec<String>),
    Control(String, &'static str),
    Logs(String),
}

pub(crate) type OnAct = std::rc::Rc<dyn Fn(Act, &mut Window, &mut App)>;

/// "Native service", "Docker container", "Docker, started outside".
pub(crate) fn kind_text(i: &Item) -> &'static str {
    match i.status.kind() {
        "docker" if i.is_managed() => t!("Docker container"),
        "docker" => t!("Docker, started outside"),
        "service" => t!("Native service"),
        "windows-service" => t!("Windows service"),
        _ => t!("Program"),
    }
}

/// Running or stopped, and connected or not (nothing when not known).
pub(crate) fn pills(theme: &gpui_kit::component::Theme, i: &Item) -> Vec<Div> {
    let mut v = vec![if i.status.running { ui::pill(theme, Tone::Good, t!("Running")) } else { ui::pill(theme, Tone::Bad, t!("Stopped")) }];
    if i.status.running {
        match i.more.connected {
            Some(true) => v.push(ui::pill(theme, Tone::Good, t!("Connected"))),
            Some(false) => v.push(ui::pill(theme, Tone::Warn, t!("Not connected"))),
            None => {}
        }
    }
    v
}

/// The second line's end: its connectors and its local page.
fn about(i: &Item) -> String {
    let page = match i.status.page_port() {
        Some(p) => t!("local page on port {port}", port = p),
        None => t!("local page off").to_string(),
    };
    match i.more.connectors {
        Some(1) => t!("1 connector · {page}", page = page),
        Some(n) => t!("{n} connectors · {page}", n = n, page = page),
        None => page,
    }
}

/// The update `offer` is for this gateway: Some(None) it can take it,
/// Some(why) not from here; None: nothing newer (or not known).
pub(crate) fn newer(i: &Item, offer: Option<&Offer>, windows: bool) -> Option<Option<String>> {
    let o = offer?;
    let v = i.status.version.as_deref()?;
    releases::is_newer(&o.version, v, false).then(|| gateway::offer_blocker(&i.status, o, windows))
}

/// The gateways, one row each with its own Update, Stop or Start, Restart
/// and Logs; the row opens the gateway.
pub(crate) fn card(theme: &gpui_kit::component::Theme, l: &List, offer: Option<&Offer>, windows: bool, busy: bool, act: OnAct) -> Div {
    let rows = l.items.iter().enumerate().map(|(n, i)| {
        let id = i.id();
        let go = |a: Act| {
            let act = act.clone();
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                // The row under the button opens the gateway.
                cx.stop_propagation();
                act(a.clone(), w, cx)
            }
        };
        let key = |k: &str| SharedString::from(format!("gwl-{k}-{n}"));
        let to = match (&i.status.host, i.status.port) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.clone(),
            _ if i.status.config_unreadable => t!("Readable by an administrator only").to_string(),
            _ => t!("Not commissioned").to_string(),
        };
        let update = newer(i, offer, windows).and_then(|why| offer.filter(|_| why.is_none())).map(|o| {
            ui::probed(ui::button(key("update")).primary().label(t!("Update to {version}", version = o.version)).disabled(busy).on_click(go(Act::Update(id.clone()))))
        });
        let running = i.status.running;
        let controllable = i.status.kind() != "process" && !busy;
        let toggle = if running {
            ui::svc_icon_button(theme, key("stop"), Icon::new(IconName::Square), t!("Stop"), controllable, true).on_click(go(Act::Control(id.clone(), "stop")))
        } else {
            ui::svc_icon_button(theme, key("start"), Icon::new(IconName::Play), t!("Start"), controllable, false).on_click(go(Act::Control(id.clone(), "start")))
        };
        let two = |a: String, b: String, strong: bool| {
            v_flex()
                .min_w_0()
                .child(div().when(strong, |d| d.font_weight(FontWeight::MEDIUM)).when(!strong, |d| d.text_sm()).child(a))
                .child(div().text_size(px(13.)).text_color(theme.muted_foreground).child(b))
        };
        let version = i.status.version.clone().unwrap_or_else(|| t!("version not known").into());
        let open = act.clone();
        let id2 = id.clone();
        h_flex()
            .id(key("row"))
            .gap_3()
            .flex_wrap()
            .items_center()
            .px(px(16.))
            .py(px(12.))
            .when(n > 0, |r| r.border_t_1().border_color(theme.border))
            .cursor_pointer()
            .hover(|r| r.bg(theme.list_hover))
            .on_click(move |_, w, cx| open(Act::Open(id2.clone()), w, cx))
            .child(ui::product_logo(ui::Product::Gateway, 28.))
            .child(two(i.name.clone(), format!("{} · {version}", kind_text(i)), true).flex_1().min_w(px(170.)))
            .child(two(to, about(i), false).flex_1().min_w(px(170.)))
            .child(h_flex().gap_1p5().flex_wrap().children(pills(theme, i)))
            .child(
                h_flex()
                    .gap(ui::button_gap())
                    .items_center()
                    .flex_shrink_0()
                    .children(update)
                    .child(ui::probed(toggle))
                    .child(ui::probed(ui::svc_icon_button(theme, key("restart"), Icon::new(IconName::RotateCw), t!("Restart"), controllable && running, false).on_click(go(Act::Control(id.clone(), "restart")))))
                    .child(ui::probed(ui::svc_icon_button(theme, key("logs"), Icon::new(IconName::File), t!("Logs"), true, false).on_click(go(Act::Logs(id.clone())))))
                    .child(Icon::new(IconName::ChevronRight).size(px(16.)).text_color(theme.muted_foreground)),
            )
    });
    let old = offer.map(|o| l.updatable(o, windows)).unwrap_or_default();
    let line = match (offer, old.as_slice()) {
        (None, _) => t!("Looking for gateway updates…").to_string(),
        (Some(_), []) => t!("The gateways managed here are up to date.").to_string(),
        (Some(o), [one]) => t!("{name} can be updated to {version}.", name = one.name, version = o.version),
        (Some(o), many) => t!("{n} gateways can be updated to {version}: {names}", n = many.len(), version = o.version, names = many.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join(", ")),
    };
    let ids: Vec<String> = old.iter().map(|i| i.id()).collect();
    ui::panel(theme).p_0().gap_0().children(rows).child(
        h_flex()
            .gap_3()
            .flex_wrap()
            .items_center()
            .px(px(16.))
            .py(px(10.))
            .border_t_1()
            .border_color(theme.border)
            .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(theme.muted_foreground).child(line))
            .when(ids.len() > 1, |r| {
                r.child(ui::probed(ui::button("gwl-update-all").outline().label(t!("Update all {n}", n = ids.len())).disabled(busy).on_click(move |_, w, cx| act(Act::UpdateAll(ids.clone()), w, cx))))
            }),
    )
}

/// The Add gateway button, in the page's title row.
pub(crate) fn add_button(id: &'static str, busy: bool, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    ui::probed(ui::button(id).primary().icon(Icon::new(IconName::Plus)).label(t!("Add gateway")).disabled(busy).on_click(on_click)).into_any_element()
}

/// "Rename": only the name shown. `on_ok` gets the new one.
pub(crate) fn open_rename(l: &List, item: &Item, on_ok: std::rc::Rc<dyn Fn(String, &mut App)>, window: &mut Window, cx: &mut App) {
    let (list, id, name) = (l.clone(), item.id(), item.name.clone());
    let view = cx.new(|cx| {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
        let sub = cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify());
        input.update(cx, |i, cx| i.focus(window, cx));
        Rename { list, id, input, on_ok, _sub: sub }
    });
    crate::modal::open(crate::modal::Modal { title: t!("Rename {name}", name = item.name).into(), body: view.into(), width: 460., icon: None, on_close: None }, cx);
}

struct Rename {
    list: List,
    id: String,
    input: Entity<InputState>,
    on_ok: std::rc::Rc<dyn Fn(String, &mut App)>,
    _sub: Subscription,
}

impl Render for Rename {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let name = self.input.read(cx).value().trim().to_string();
        let taken = self.list.name_taken(&name, Some(&self.id));
        let on_ok = self.on_ok.clone();
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(theme.muted_foreground).child(t!("Only the name shown here changes. The container or service keeps its own.")))
            .child(ui::probed_input(Input::new(&self.input)))
            .when(taken, |b| b.child(ui::outcome(&theme, Tone::Bad, t!("A gateway here already has this name."))))
            .child(
                h_flex()
                    .gap(ui::button_gap())
                    .justify_end()
                    .child(ui::probed(ui::button("gw-rename-cancel").outline().label(t!("Cancel")).on_click(|_, _, cx| crate::modal::close(cx))))
                    .child(ui::probed(ui::button("gw-rename-ok").primary().label(t!("Rename")).disabled(name.is_empty() || taken).on_click(move |_, _, cx| {
                        crate::modal::close(cx);
                        on_ok(name.clone(), cx);
                    }))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{about, kind_text, newer, Item, Offer};
    use sentient_installer_core::gateway::Status;
    use sentient_installer_core::gateway_many::More;

    fn item(s: Status) -> Item {
        Item { name: "Oven".into(), status: s, more: More { connectors: Some(2), ..More::default() }, recorded: false }
    }

    #[test]
    fn a_row_says_how_it_runs_and_what_it_can_do() {
        let ours = item(Status { installed: true, container: Some("sentient-gateway-oven".into()), managed: true, version: Some("4.18.7".into()), page_url: Some("http://127.0.0.1:8643/".into()), ..Status::default() });
        assert_eq!((kind_text(&ours), about(&ours).as_str()), ("Docker container", "2 connectors · local page on port 8643"));
        let compose = item(Status { managed: false, page_url: None, ..ours.status.clone() });
        assert_eq!((kind_text(&compose), about(&compose).as_str()), ("Docker, started outside", "2 connectors · local page off"));
        let o = Offer::of_tag("4.19.1".into());
        assert_eq!(newer(&ours, Some(&o), false), Some(None));
        // Started outside: there is an update, and why it is not offered here.
        assert!(newer(&compose, Some(&o), false).unwrap().is_some());
        assert_eq!(newer(&ours, None, false), None);
        assert_eq!(newer(&item(Status { version: Some("4.19.1".into()), ..ours.status }), Some(&o), false), None);
    }
}
