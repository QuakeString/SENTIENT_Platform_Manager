// Copyright © 2016-2026 The SENTIENT Authors

//! About and preferences of the Platform Manager itself (not of SENTIENT:
//! that is Platform settings). Opens from the (i) at the bottom of the
//! menu. One column: the program and its version with its update state,
//! then preferences and support, the company with the build and the
//! third-party licences, and where it lives as a quiet footer.

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Disableable as _, h_flex, v_flex, button::ButtonVariants as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use sentient_installer_core::releases::Channel;

use crate::ui::{self, Tone};
use crate::updates::UpdateState;

/// The company, every field in one place. Sources: the name as the
/// installers and packages give it (build.rs, packaging/), the support
/// address as the Linux packages give it (packaging/linux,
/// packaging/arch), the copyright as assets/licence.txt has it, the logo
/// from the company website's repository (public/logo.svg).
pub mod company {
    pub const NAME: &str = "INVENIA SYSTEMS";
    /// Not confirmed yet: the website repository is inveniasystems.com.
    pub const WEBSITE: &str = crate::self_install::COMPANY_WEBSITE;
    pub const SUPPORT_EMAIL: &str = "support@invenia.in";
    /// Not confirmed yet.
    pub const DOCS: &str = "https://docs.invenia.in";
    pub const COPYRIGHT: &str = "Copyright © 2026 INVENIA SYSTEMS and the SENTIENT Authors. All rights reserved.";
    /// Its artwork is 70.0 × 14.12 (viewBox).
    pub const LOGO: &str = "logos/invenia-systems.svg";
    pub const LOGO_ASPECT: f32 = 70.000_59 / 14.122_055;
}

/// "What's new" for the Platform Manager, on the Update screen.
pub struct ShowWhatsNew;

pub struct AboutPage {
    updates: Entity<UpdateState>,
    /// The support file just made, or why it was not.
    support: Option<Result<std::path::PathBuf, String>>,
    making: bool,
    /// Saving the background preferences failed (start at sign-in).
    bg_error: Option<String>,
    /// Copy version info was clicked a moment ago: its label says Copied.
    copied: bool,
    _observe: Subscription,
    _tasks: Vec<Task<()>>,
    _self_update: Option<Subscription>,
}

impl EventEmitter<ShowWhatsNew> for AboutPage {}

impl AboutPage {
    /// Start at sign-in, the tray, and what closing the window does
    /// (crate::background). Without the tray there is no background part:
    /// the other two do not apply and are off.
    fn background_rows(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use gpui_kit::component::{Disableable as _, switch::Switch};
        let p = crate::bg_app::prefs(cx);
        let set = |f: fn(&mut crate::background::Prefs, bool)| {
            cx.listener(move |this: &mut Self, v: &bool, _, cx| {
                let mut p = crate::bg_app::prefs(cx);
                f(&mut p, *v);
                this.bg_error = crate::bg_app::set_prefs(p, cx).err();
                cx.notify();
            })
        };
        let tray_help = if p.show_tray && !crate::bg_app::tray_up(cx) {
            t!("This desktop shows no tray icons (on GNOME, the AppIndicator extension adds them): the Platform Manager runs as without a tray.")
        } else {
            t!("An icon by the clock: click it to open or close the window; its menu has the latest notifications, the instances and Exit. The instances are checked in the background.")
        };
        let mut rows = vec![
            pref_row(theme, t!("Show in the system tray"), Some(tray_help), Switch::new("bg-tray").checked(p.show_tray).on_click(set(|p, v| p.show_tray = v))).into_any_element(),
            pref_row(
                theme,
                t!("Start at sign-in"),
                Some(t!("In the background, with the tray icon; the window opens when you click it.")),
                Switch::new("bg-signin").checked(p.show_tray && crate::background::autostart_on()).disabled(!p.show_tray).on_click(set(|p, v| p.start_at_signin = v)),
            )
            .into_any_element(),
            pref_row(
                theme,
                t!("Closing the window quits"),
                Some(t!("Off: closing the window leaves the Platform Manager in the tray. Exit from the tray menu quits.")),
                Switch::new("bg-close").checked(!p.show_tray || p.close_quits).disabled(!p.show_tray).on_click(set(|p, v| p.close_quits = v)),
            )
            .into_any_element(),
        ];
        if let Some(e) = &self.bg_error {
            rows.push(ui::outcome(theme, Tone::Bad, t!("Could not change starting at sign-in: {error}", error = e)).into_any_element());
        }
        rows
    }
}

impl AboutPage {
    pub fn new(updates: Entity<UpdateState>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&updates, |_, _, cx| cx.notify());
        // The pill follows the Platform Manager's own update (crate::manager::update).
        let _self_update = cx.try_global::<crate::manager::update::SelfUpdateJob>().map(|j| j.0.clone()).map(|job| cx.observe(&job, |_, _, cx| cx.notify()));
        Self { updates, support: None, making: false, bg_error: None, copied: false, _observe, _tasks: Vec::new(), _self_update }
    }

    fn copy_version_info(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(crate::updates::version_info()));
        self.copied = true;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
            this.update(cx, |page, cx| {
                page.copied = false;
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
        cx.notify();
    }

    /// The company block: the logo, the website and support address, this
    /// build, and the copyright with Copy version info and Third-party
    /// licences at the bottom right.
    fn company_panel(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        let link = |id: &'static str, label: &str, url: String| -> AnyElement {
            // On the label's line, as the Build value: a link is shorter
            // than a control, so it is centred on a control-tall line.
            ui::on_control_line(crate::ui::probed(
                crate::ui::button(id)
                    .link()
                    .label(SharedString::from(label.to_string()))
                    .icon(IconName::ExternalLink)
                    .on_click(move |_, _, cx| ui::open_url(&url, cx)),
            ))
            .into_any_element()
        };
        // On the label's line (ui::row_text).
        let value = |t: String| ui::row_text(t).into_any_element();
        let host = company::WEBSITE.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/');
        let build = t!(
            "{version} · commit {commit} · built {date} · {profile}",
            version = crate::updates::manager_version(),
            commit = crate::updates::build_commit(),
            date = crate::updates::build_date(),
            profile = crate::updates::build_profile()
        );
        let rows = vec![
            ui::SettingRow::wide(t!("Website"), None, link("about-website", host, company::WEBSITE.to_string())),
            ui::SettingRow::wide(t!("Support"), None, link("about-email", company::SUPPORT_EMAIL, format!("mailto:{}", company::SUPPORT_EMAIL))),
            ui::SettingRow::wide(
                t!("Build"),
                Some(t!("The version, the commit it was built from, the day it was built and whether it is a release or a debug build. Copy version info puts this on the clipboard for a support request.").into()),
                value(build),
            ),
        ];
        let logo_h = 28.;
        ui::panel(theme)
            .gap_0()
            .px_0()
            .py_0()
            .child(
                h_flex()
                    .px(px(18.))
                    .pt(px(16.))
                    .pb(px(6.))
                    .child(
                        div()
                            .id("about-company-logo")
                            .cursor_pointer()
                            .child(img(company::LOGO).h(px(logo_h)).w(px(logo_h * company::LOGO_ASPECT)).flex_shrink_0())
                            .tooltip(ui::tooltip(company::NAME))
                            .on_click(|_, _, cx| ui::open_url(company::WEBSITE, cx)),
                    ),
            )
            .children(rows.into_iter().enumerate().map(|(i, mut r)| {
                r.first = i == 0;
                ui::setting_row(theme, r, cx)
            }))
            .child(
                h_flex()
                    .px(px(18.))
                    .py(px(12.))
                    .gap_3()
                    .flex_wrap()
                    .items_center()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(div().flex_1().min_w(px(200.)).text_size(px(12.)).text_color(theme.muted_foreground).child(company::COPYRIGHT))
                    // ml_auto: on a line of their own (a narrow window) the
                    // buttons stay at the right.
                    .child(ui::button_row(vec![
                        crate::ui::button("about-copy-version")
                            .outline()
                            .icon(if self.copied { IconName::Check } else { IconName::Copy })
                            .label(if self.copied { t!("Copied") } else { t!("Copy version info") })
                            .on_click(cx.listener(|this, _, _, cx| this.copy_version_info(cx)))
                            .into_any_element(),
                        crate::ui::button("about-licences")
                            .outline()
                            .label(t!("Third-party licences"))
                            .on_click(|_, _, cx| open_licences(cx))
                            .into_any_element(),
                    ])
                    .ml_auto()),
            )
    }

    fn make_support_file(&mut self, cx: &mut Context<Self>) {
        self.making = true;
        let task = cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { crate::support::create() }).await;
            this.update(cx, |page, cx| {
                page.support = Some(r);
                page.making = false;
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
        cx.notify();
    }
}

fn tile(theme: &gpui_kit::component::Theme, id: &'static str, icon: IconName, title: &'static str, about: impl Into<SharedString>) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_1()
        .min_w(px(200.))
        .gap_3()
        .items_start()
        .p_3()
        .rounded(theme.radius)
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .hover(|d| d.border_color(theme.primary))
        .child(Icon::new(icon).size_4().text_color(theme.primary).mt_0p5())
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_size(px(13.)).text_color(theme.muted_foreground).child(about.into())),
        )
}

fn pref_row(theme: &gpui_kit::component::Theme, label: &'static str, about: Option<&'static str>, control: impl IntoElement) -> Div {
    h_flex()
        .gap_3()
        .items_center()
        // Every row as tall as one with a segmented control, so switch
        // rows and choice rows line up.
        .min_h(px(51.))
        .py_2p5()
        .border_t_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(div().text_sm().child(label))
                .when_some(about, |c, a| c.child(crate::ui::button(SharedString::from(format!("ahelp-{label}"))).ghost().icon(IconName::Info).tooltip(a))),
        )
        .child(control)
}

impl Render for AboutPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let u = self.updates.read(cx);
        let version = crate::updates::manager_version();
        let checking = u.checking;
        let channel = u.prefs.channel;
        let daily = u.prefs.daily;
        let delta = u.prefs.delta;
        let last = u.last_checked();
        // Only two pills: "Up to date" or, where it cannot be installed from
        // here (a Flatpak), "Update available". Before a check
        // has answered in this run there is no pill and the line says so.
        // The Microsoft Store build is updated by the Store: no check, pill,
        // channel or schedule for it here (SENTIENT's own updates keep
        // theirs on the Update page).
        let store = crate::store::is_store();
        let updating = crate::manager::update::self_updating(cx);
        let state: Option<(Tone, &str)> = match (&u.found, u.manager()) {
            _ if store => None,
            (_, Some(_)) if updating => Some((Tone::Neutral, t!("Updating"))),
            (_, Some(_)) => Some((Tone::Warn, t!("Update available"))),
            (Some(f), None) if f.manager.is_ok() => Some((Tone::Good, t!("Up to date"))),
            _ => None,
        };
        // The version alone until a check has answered, then what it found.
        let version_line = match (&u.found, u.manager()) {
            _ if store => t!("Version {version}. {store_updates}", version = version, store_updates = crate::updates::store_updates()),
            _ if checking => t!("Version {version} · checking for updates…", version = version),
            (_, Some(o)) if updating => t!("Version {version} · updating to {new}", version = version, new = o.version),
            (_, Some(o)) => t!("Version {version} · {new} available", version = version, new = o.version),
            (Some(f), None) if f.manager.is_ok() => t!("Version {version} · up to date", version = version),
            _ => t!("Version {version}", version = version),
        };
        let _ = &last;
        // The newer version, installed from here as on Update and in the
        // notice (which "Not now" hides): its progress shows in the notice.
        let offer = u.manager().filter(|_| !store).cloned();
        let blocked = offer.as_ref().is_some_and(|o| o.unsigned && o.signing_started);
        let can_install = offer.as_ref().is_some_and(|o| o.installer.is_some());
        // The button says it already: no "Update available" pill beside it.
        let state = state.filter(|_| !can_install);
        // A Flatpak has no file to install: say what updates it.
        #[cfg(target_os = "linux")]
        let elsewhere = (offer.is_some() && matches!(crate::self_install::owner_cached(), Some(crate::self_install::PackageOwner::Flatpak(_))))
            .then(|| t!("This Platform Manager is a Flatpak: Flatpak updates it (Software, or flatpak update)."));
        #[cfg(not(target_os = "linux"))]
        let elsewhere: Option<&'static str> = None;
        // The mockup's K6: one centred column; the product line with its
        // state and buttons on the right; captioned groups; icon tiles; the
        // paths as a footer line.
        let hero = ui::panel(&theme).child(
            h_flex()
                .gap_4()
                .items_center()
                .flex_wrap()
                .child(ui::product_logo(ui::Product::Manager, 48.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(200.))
                        .child(div().text_size(px(16.)).font_weight(FontWeight::MEDIUM).child("SENTIENT Platform Manager"))
                        .child(div().text_sm().text_color(theme.muted_foreground).child(version_line))
                        .children(elsewhere.map(|e| div().text_sm().text_color(theme.muted_foreground).child(e))),
                )
                .child(
                    h_flex()
                        .gap(crate::ui::button_gap())
                        .flex_wrap()
                        .ml_auto()
                        .justify_end()
                        .items_center()
                        .when_some(state, |r, (tone, text)| r.child(ui::pill(&theme, tone, text)))
                        .child(crate::ui::probed(crate::ui::button("about-notes").outline().label(t!("What's new")).on_click(cx.listener(|_, _, _, cx| cx.emit(ShowWhatsNew)))))
                        .when(!store, |r| {
                            r.child(crate::ui::probed(
                                crate::ui::button("about-check")
                                    .outline()
                                    .label(if checking { t!("Checking") } else { t!("Check for updates") })
                                    .disabled(checking)
                                    .on_click(cx.listener(|this, _, _, cx| this.updates.update(cx, |u, cx| u.check_now(cx)))),
                            ))
                        })
                        .when(can_install, |r| {
                            r.child(crate::ui::probed(
                                crate::ui::button("about-install")
                                    .primary()
                                    .label(if updating { t!("Updating") } else { t!("Update and restart") })
                                    .disabled(updating || blocked)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let offer = this.updates.read(cx).manager().cloned();
                                        if let Some(job) = cx.try_global::<crate::manager::update::SelfUpdateJob>().map(|j| j.0.clone()) {
                                            crate::manager::update::start_manager_update(&job, offer, cx);
                                        }
                                        cx.notify();
                                    })),
                            ))
                        }),
                ),
        );
        let channels = ui::seg_track(&theme).children(Channel::ALL.into_iter().map(|c| {
            ui::seg_item(&theme, SharedString::from(format!("about-channel-{c:?}")), crate::i18n::tr_dyn(c.label()), c == channel)
                .on_click(cx.listener(move |this, _, _, cx| this.updates.update(cx, |u, cx| u.set_channel(c, cx))))
        }));
        let checks = ui::seg_track(&theme)
            .child(ui::seg_item(&theme, "about-daily", t!("Daily"), daily).on_click(cx.listener(|this, _, _, cx| this.updates.update(cx, |u, cx| u.set_daily(true, cx)))))
            .child(ui::seg_item(&theme, "about-by-hand", t!("Manually"), !daily).on_click(cx.listener(|this, _, _, cx| this.updates.update(cx, |u, cx| u.set_daily(false, cx)))));
        // Appearance (the shell mockup's S7): the theme, and the menu showing
        // the desktop behind the window where the desktop can blur it.
        let choice = crate::theme::Choice::saved();
        let themes = ui::seg_track(&theme).children(crate::theme::Choice::ALL.into_iter().map(|c| {
            ui::seg_item_with(&theme, SharedString::from(format!("about-theme-{c:?}")), crate::manager::shell::theme_icon(c), c.label(), c == choice).on_click(cx.listener(move |_, _, window, cx| {
                crate::theme::choose(c, Some(window), cx);
                cx.notify();
            }))
        }));
        let supported = crate::manager::shell::see_through_supported();
        let see_through = gpui_kit::component::switch::Switch::new("see-through")
            .checked(supported && crate::manager::shell::Appearance::get().see_through)
            .disabled(!supported)
            .on_click(cx.listener(|_, v: &bool, window, cx| {
                let v = *v;
                crate::manager::shell::Appearance::set(|a| a.see_through = v);
                window.set_background_appearance(if v { WindowBackgroundAppearance::Blurred } else { WindowBackgroundAppearance::Opaque });
                cx.notify();
                window.refresh();
            }));
        let appearance = ui::panel(&theme)
            .gap_0()
            .py_1()
            .child(pref_row(&theme, t!("Theme"), None, themes).border_t_0())
            .child(pref_row(
                &theme,
                t!("Translucent menu"),
                Some(crate::manager::shell::see_through_why_not().unwrap_or(t!("Shows the desktop blurred behind the menu (KDE Plasma, Hyprland, picom, Windows). On X11 a change shows after the Platform Manager starts again."))),
                see_through,
            ));
        let prefs = ui::panel(&theme)
            .gap_0()
            .py_1()
            .child(pref_row(&theme, t!("Language"), None, {
                // "Follow system", then every language with translations in
                // this build (crate::i18n), each by its own name.
                let current = crate::manager::shell::Appearance::get().language;
                let follow = t!("Follow system");
                let name: SharedString = if current == crate::i18n::SYSTEM {
                    follow.into()
                } else {
                    crate::i18n::LANGUAGES.iter().find(|(c, _)| *c == current).map(|(_, n)| *n).unwrap_or("English").into()
                };
                { use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem}; crate::ui::button("about-language")
                    .outline()
                    .label(name)
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        let choose = |code: &'static str| move |_: &gpui_kit::ClickEvent, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
                            crate::manager::shell::Appearance::set(|a| a.language = code.to_string());
                            crate::i18n::set(code);
                            cx.refresh_windows();
                            window.refresh();
                        };
                        let mut menu = menu.scrollable(true).max_h(gpui_kit::px(420.)).item(PopupMenuItem::new(follow).checked(current == crate::i18n::SYSTEM).on_click(choose(crate::i18n::SYSTEM))).separator();
                        for (code, native) in crate::i18n::available() {
                            menu = menu.item(PopupMenuItem::new(native).checked(code == current).on_click(choose(code)));
                        }
                        menu
                    }) }
            }).border_t_0())
            .when(!store, |p| {
                p.child(pref_row(&theme, t!("Update channel"), Some(t!("Release candidates arrive earlier and are less tested.")), channels))
                    .child(pref_row(&theme, t!("Check for updates"), None, checks))
            })
            .child(pref_row(
                &theme,
                t!("Delta updates"),
                Some(t!("An update downloads only what changed since the installed version. When this is off, updates download the complete files.")),
                gpui_kit::component::switch::Switch::new("about-delta").checked(delta).on_click(cx.listener(|this, v: &bool, _, cx| {
                    let v = *v;
                    this.updates.update(cx, |u, cx| u.set_delta(v, cx));
                })),
            ))
            .children(self.background_rows(&theme, cx));
        crate::ui::set_stacked(f32::from(_window.viewport_size().width) < crate::ui::ROW_STACK_W);
        let company = self.company_panel(&theme, cx);
        let log_path = crate::jobs::activity_log();
        let support = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_stretch()
                    .child(tile(&theme, "about-log", IconName::File, t!("Open the log"), t!("Every action and error, with timestamps.")).on_click(move |_, window, cx| {
                        // In the app, with the Logs page's tools: never an
                        // outside program that may fail silently.
                        let path = log_path.clone();
                        let view = cx.new(|cx| crate::manager::logs::LogView::file(path, window, cx));
                        crate::modal::open(crate::modal::Modal { title: t!("Platform Manager log").into(), body: view.into(), width: 1000., icon: None, on_close: None }, cx);
                    }))
                    .child(
                        tile(&theme, "about-support", IconName::ArrowDown, t!("Create a support file"), if self.making { t!("Collecting…") } else { t!("Logs, versions and settings in one file. Passwords are left out.") })
                            .on_click(cx.listener(|this, _, _, cx| this.make_support_file(cx))),
                    )
                    .child(tile(&theme, "about-docs", IconName::BookOpen, t!("Documentation"), t!("Guides and help on {site}.", site = company::DOCS.trim_start_matches("https://"))).on_click(|_, _, cx| ui::open_url(company::DOCS, cx))),
            )
            .children(self.support.as_ref().map(|r| match r {
                Ok(p) => ui::outcome(&theme, Tone::Good, t!("Support file saved: {path}", path = p.display())).into_any_element(),
                Err(e) => ui::outcome(&theme, Tone::Bad, t!("The support file could not be made: {error}", error = e)).into_any_element(),
            }));
        let caption = |t: &'static str| div().px_0p5().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(t.to_uppercase());
        // The paths: one line each, the middle cut when long, and Copy.
        let place = |id: &'static str, line: String, path: String| {
            let copy = path.clone();
            h_flex()
                .max_w_full()
                .gap(crate::ui::button_gap())
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .text_color(theme.muted_foreground)
                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(line))
                .child(crate::ui::button(id).ghost().label(t!("Copy")).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))))
        };
        let footer = v_flex()
            .gap_0p5()
            // The Microsoft Store build: the app is the Store's; the copy
            // that does the work lives in ProgramData (crate::store).
            .child({
                let path = crate::self_install::manager_dir().display().to_string();
                let short = ui::middle_ellipsis(&path, 64);
                let line = if crate::store::is_store() { t!("From the Microsoft Store; helper in {path}", path = short) } else { t!("Installed in {path}", path = short) };
                place("copy-installed", line, path)
            })
            .child({
                let path = crate::updates::prefs_dir().display().to_string();
                let line = t!("Data in {path}", path = ui::middle_ellipsis(&path, 64));
                place("copy-data", line, path)
            });
        v_flex()
            .id("about")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scrollbar()
            .p(px(crate::ui::PAGE_PAD))
            .bg(theme.muted)
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(ABOUT_W))
                    .gap(px(14.))
                    .child(hero)
                    .child(v_flex().gap_2().child(caption(t!("Appearance"))).child(appearance))
                    .child(v_flex().gap_2().child(caption(t!("Preferences"))).child(prefs))
                    .child(v_flex().gap_2().child(caption(t!("Support"))).child(support))
                    .child(v_flex().gap_2().child(caption(t!("About"))).child(company))
                    .child(footer),
            )
    }
}

/// About's content column: centred, at most this wide. The notices above
/// the page (an update running, one offered) follow it there.
pub const ABOUT_W: f32 = 800.;

// ---------------------------------------------------------------------------
// Third-party licences
// ---------------------------------------------------------------------------

/// The open-source components and their licences (crate::third_party), in
/// the shared dialog: only the list scrolls; a row opens its source.
pub fn open_licences(cx: &mut App) {
    let view = cx.new(|_| Licences { scroll: UniformListScrollHandle::new() });
    let footer = cx.new(|_| LicencesFooter);
    crate::modal::open(crate::modal::Modal { title: t!("Third-party licences").into(), body: view.into(), width: 820., icon: None, on_close: None }, cx);
    crate::modal::set_footer(footer.into(), cx);
    crate::modal::set_list_body(cx);
}

struct Licences {
    scroll: UniformListScrollHandle,
}

const LIC_ROW_H: f32 = 32.;
const LIC_VERSION_W: f32 = 90.;
/// The narrowest the name and licence columns get (a narrow window).
const LIC_MIN_W: f32 = 120.;
const LIC_LICENCE_W: f32 = 280.;

impl Render for Licences {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let items: Vec<&'static crate::third_party::Component> = crate::third_party::components().collect();
        let count = items.len();
        let colors = (theme.foreground, theme.muted_foreground, theme.border, theme.accent);
        let list = uniform_list("licences-list", count, move |range, _, _| {
            let (fg, muted, line, hover) = colors;
            range
                .map(|i| {
                    let c = items[i];
                    let url = c.repository.clone();
                    h_flex()
                        .id(("lic-row", i))
                        .w_full()
                        .h(px(LIC_ROW_H))
                        .px(px(12.))
                        .gap(px(12.))
                        .items_center()
                        .text_size(px(13.))
                        .border_t_1()
                        .border_color(if i == 0 { gpui_kit::transparent_black() } else { line })
                        .when(!url.is_empty(), |d| d.cursor_pointer().hover(move |d| d.bg(hover)).on_click(move |_, _, cx| ui::open_url(&url, cx)))
                        .child(div().flex_1().min_w(px(LIC_MIN_W)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(fg).child(c.name.clone()))
                        .child(div().w(px(LIC_VERSION_W)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(muted).child(c.version.clone()))
                        .child(div().w(px(LIC_LICENCE_W)).min_w(px(LIC_MIN_W)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(muted).child(c.license.clone()))
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1()
        .min_h_0();
        let head = |t: &'static str| div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(t.to_uppercase());
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_sm()
                    .child(t!("The Platform Manager is built with {count} open-source components.", count = count))
                    .child(crate::ui::info(
                        "licences-help".into(),
                        t!("Each is used under the licence shown (where there is a choice, any one of them). A row opens the component's source, where its licence text is.\n\nThe list is made from the program's dependencies when it is built.").into(),
                    )),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .h(px(LIC_ROW_H))
                            .px(px(12.))
                            .gap(px(12.))
                            .items_center()
                            .bg(theme.muted)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(div().flex_1().min_w(px(LIC_MIN_W)).child(head(t!("Component"))))
                            .child(div().w(px(LIC_VERSION_W)).flex_shrink_0().child(head(t!("Version"))))
                            .child(div().w(px(LIC_LICENCE_W)).min_w(px(LIC_MIN_W)).child(head(t!("Licence")))),
                    )
                    .child(list),
            )
    }
}

struct LicencesFooter;

impl Render for LicencesFooter {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex().justify_end().child(ui::probed(ui::button("licences-close").outline().label(t!("Close")).on_click(|_, _, cx| crate::modal::close(cx))))
    }
}
