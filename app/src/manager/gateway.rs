// Copyright © 2016-2026 The SENTIENT Authors

//! Gateway: the Sentient Gateways on this computer (crate::gateway in the
//! installer core). With more than one the page opens with their list
//! (crate::manager::gateway_list), and each opens from it; one alone is
//! shown at once. Shows what is installed and whether it runs; installs it
//! when there is none, updates it to the newest gateway release on the
//! update channel, starts, stops and restarts it, and opens its local page.

use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme, Disableable as _, h_flex, v_flex,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
    menu::PopupMenuItem,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use sentient_installer_core::compatibility::Need;
use sentient_installer_core::gateway::{self, Offer, Settings, Status};
use sentient_installer_core::gateway_compose::Connection;
use sentient_installer_core::gateway_package::{self, NoPackage, Package, RunsAs};

use sentient_installer_core::gateway_settings::{self as gs, GwSettings};

use crate::gateway_record::GatewayRecord;
use crate::gateways::{self, List};
use crate::manager::gateway_list::{self, Act};
use sentient_installer_core::gateway_many as many;
use crate::manager::gateway_settings::{GatewaySettingsCard, Work};
use crate::installation::InstallationRecord;
use crate::jobs::{Job, JobState};
use crate::ui::{self, Tone};
use crate::updates::UpdateState;

const REFRESH: Duration = Duration::from_secs(5);

pub struct GatewayPage {
    /// The gateways here (None while looking), the one opened from the list
    /// (its id), and the Add gateway form open.
    list: Option<List>,
    open: Option<String>,
    adding: bool,
    /// The one shown: the only one, or the one opened. Not installed: none
    /// here, or the list shows.
    status: Option<Status>,
    /// None installed: what an install could use here.
    can: CanRun,
    /// The SENTIENT on this computer ("" when there is none or its version
    /// is not known).
    sentient: String,
    /// The gateway the Platform Manager was asked to manage (crate::gateway_record).
    record: Option<GatewayRecord>,
    /// The job that runs now: shown under the buttons when it ends.
    action: Option<&'static str>,
    updates: Entity<UpdateState>,
    form: InstallForm,
    /// A removal or an install runs: once it went through, the form is
    /// cleared (once).
    clear_armed: bool,
    problem: Option<SharedString>,
    job: Entity<Job>,
    /// The settings card (crate::manager::gateway_settings), what it shows,
    /// when and of which gateway it was read.
    card: Entity<GatewaySettingsCard>,
    settings: Option<Result<GwSettings, String>>,
    settings_read: Option<(String, std::time::Instant)>,
    /// The settings' Apply and password job, shown in place of the card
    /// (crate::manager::jobview) until "Back to Gateway".
    settings_job: Entity<Job>,
    shown: Option<String>,
    /// This computer's SENTIENT, for the card's "Open in SENTIENT".
    sentient_url: Option<String>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

/// The card's values are read again at most this often while the page shows.
const SETTINGS_REREAD: Duration = Duration::from_secs(30);

impl GatewayPage {
    pub fn new(record: Option<InstallationRecord>, updates: Entity<UpdateState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // This SENTIENT's MQTT, the usual place for a gateway on the same computer.
        let port = record.as_ref().map(|r| r.stack.mqtt_port).unwrap_or(1883);
        let sentient_url = record.as_ref().map(|r| r.url());
        let form = InstallForm::new("127.0.0.1", port, window, cx);
        let job = cx.new(|_| Job::new());
        let settings_job = cx.new(|_| Job::new());
        let me = cx.entity().downgrade();
        let card = cx.new(|_| {
            GatewaySettingsCard::new(
                None,
                std::rc::Rc::new(move |w: Work, window: &mut Window, cx: &mut App| {
                    me.update(cx, |p, cx| p.run_work(w, window, cx)).ok();
                }),
            )
        });
        let mut subs = vec![
            cx.observe(&settings_job, |page: &mut Self, job, cx| {
                if matches!(job.read(cx).state(), JobState::Done(_) | JobState::Failed(_)) {
                    page.settings_read = None;
                    page.card.update(cx, |c, _| c.reset());
                    page.refresh(cx);
                }
                cx.notify();
            }),
            cx.observe(&job, |page: &mut Self, job, cx| {
                // The gateway removed (or installed): its old token and
                // password leave the form.
                if clears_form(page.clear_armed, job.read(cx).state()) {
                    page.form.clear();
                }
                if !job.read(cx).is_running() {
                    page.clear_armed = false;
                }
                if matches!(job.read(cx).state(), JobState::Done(_) | JobState::Failed(_)) {
                    page.refresh(cx);
                    page.updates.update(cx, |u, cx| u.check(cx));
                }
                cx.notify();
            }),
            cx.observe(&updates, |_, _, cx| cx.notify()),
        ];
        for i in form.inputs() {
            subs.push(cx.subscribe(i, |_, _, _: &InputEvent, cx| cx.notify()));
        }
        let poll = cx.spawn(async move |this, cx| loop {
            // Hidden (another page, or a server open): no reading.
            super::until_shown(super::Page::Gateway, cx).await;
            let (list, can, sentient, record) = cx.background_executor().spawn(async { read_local() }).await;
            if this.update(cx, |p, cx| {
                let first = p.status.is_none();
                p.can = can;
                p.sentient = sentient;
                p.record = record;
                p.show(list, cx);
                // Screens: the removal dialog open (SPM_DEBUG_GATEWAY_REMOVE=1).
                if first && cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_GATEWAY_REMOVE").is_some() && p.status.as_ref().is_some_and(|s| s.installed) {
                    p.open_remove(cx);
                }
                cx.notify();
            }).is_err() {
                break;
            }
            cx.background_executor().timer(REFRESH).await;
        });
        updates.update(cx, |u, cx| {
            if u.stale() {
                u.check(cx);
            }
        });
        Self {
            list: None,
            // Screens: a gateway opened, or the Add form (SPM_DEBUG_GATEWAY_OPEN=<id>|add).
            open: debug_open().filter(|o| o != "add"),
            adding: debug_open().is_some_and(|o| o == "add"),
            status: None,
            can: CanRun::default(),
            sentient: String::new(),
            record: None,
            action: None,
            updates,
            form,
            clear_armed: false,
            problem: None,
            job,
            card,
            settings: None,
            settings_read: None,
            settings_job,
            shown: None,
            sentient_url,
            _subscriptions: subs,
            _poll: poll,
        }
    }

    /// The gateways read again: which one shows, and its settings.
    fn show(&mut self, list: List, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|id| list.get(id).is_none()) {
            self.open = None;
        }
        if self.adding || list.items.is_empty() {
            self.form.prepare(&list);
        }
        let one = match &self.open {
            Some(id) => list.get(id),
            None if list.items.len() == 1 => list.items.first(),
            None => None,
        };
        let status = Status { legacy: list.legacy.clone(), legacy_image: list.legacy_image.clone(), ..one.map(|i| i.status.clone()).unwrap_or_default() };
        self.list = Some(list);
        self.read_settings_if_due(&status, cx);
        self.status = Some(status);
    }

    /// Open one from the list, go back to it, or the Add form.
    fn go(&mut self, open: Option<String>, adding: bool, cx: &mut Context<Self>) {
        self.open = open;
        self.adding = adding;
        self.problem = None;
        self.action = None;
        self.settings = None;
        self.settings_read = None;
        self.shown = None;
        self.card.update(cx, |c, _| c.reset());
        if adding {
            self.form.unprepare();
        }
        if let Some(l) = self.list.clone() {
            self.show(l, cx);
        }
        cx.notify();
    }

    /// The gateway shown, for its jobs: they act on that one only.
    fn id(&self) -> Option<String> {
        self.status.as_ref().filter(|s| s.installed).map(Status::id)
    }

    /// What a row of the list asks for.
    fn act(&mut self, a: Act, cx: &mut Context<Self>) {
        let busy = self.job.read(cx).is_running();
        match a {
            Act::Open(id) => self.go(Some(id), false, cx),
            Act::Logs(id) => {
                crate::logsource::request_gateway(Some(id));
                cx.refresh_windows();
            }
            _ if busy => {}
            Act::Control(id, action) => self.control(Some(id), action, cx),
            Act::Update(id) => {
                if let Some(o) = self.offer(cx) {
                    self.update_to(Some(id), o, cx);
                }
            }
            Act::UpdateAll(ids) => {
                if let Some(o) = self.offer(cx) {
                    self.action = Some("update");
                    self.job.update(cx, |job, cx| job.start("Updating the gateway", move |sink| update_all_here(&sink, &o, &ids), cx));
                }
            }
        }
    }

    fn offer(&self, cx: &App) -> Option<Offer> {
        self.updates.read(cx).found.as_ref().and_then(|f| f.gateway.as_ref().ok().cloned().flatten())
    }

    fn open_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(l), Some(id)) = (self.list.clone(), self.id()) else { return };
        let Some(item) = l.get(&id).cloned() else { return };
        let this = cx.entity().downgrade();
        gateway_list::open_rename(
            &l,
            &item,
            std::rc::Rc::new(move |name, cx: &mut App| {
                let id = id.clone();
                this.update(cx, |p, cx| {
                    p.action = Some("rename");
                    p.job.update(cx, |job, cx| {
                        job.start("Renaming the gateway", move |sink| gateways::rename(&id, &name).map(|m| sink(sentient_installer_core::progress::Progress::Done { message: m })), cx)
                    });
                })
                .ok();
            }),
            window,
            cx,
        );
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (list, can, sentient, record) = cx.background_executor().spawn(async { read_local() }).await;
            this.update(cx, |p, cx| {
                p.can = can;
                p.sentient = sentient;
                p.record = record;
                p.show(list, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Read the card's settings again: the first time, for another gateway
    /// (or the same one started or stopped), after a job, and every
    /// SETTINGS_REREAD. In the background; nothing is read while a
    /// settings job runs.
    fn read_settings_if_due(&mut self, status: &Status, cx: &mut Context<Self>) {
        if !status.installed {
            self.settings = None;
            self.settings_read = None;
            return;
        }
        if self.settings_job.read(cx).is_running() {
            return;
        }
        let key = format!("{}|{}|{}|{}", status.kind(), RemoveTarget::of(status, None).name, status.running, status.config_unreadable);
        let due = self.settings_read.as_ref().is_none_or(|(k, at)| *k != key || at.elapsed() > SETTINGS_REREAD);
        if !due {
            return;
        }
        self.settings_read = Some((key, std::time::Instant::now()));
        let s = status.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { local_settings(&s) }).await;
            this.update(cx, |p, cx| {
                p.settings = Some(got);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What the settings card asks for: Apply and the password as a job
    /// shown in place of the card; the test in the background, its answer
    /// on the card. A native gateway's run as root (crate::rootjob).
    fn run_work(&mut self, work: Work, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self.status.clone() else { return };
        let id = self.id();
        let as_root = status.kind() == "service" && cfg!(target_os = "linux") && !crate::rootjob::is_root();
        // Screens: a canned gateway is never changed; the job says so.
        let canned = cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_GATEWAY").is_some();
        match work {
            Work::Test => {
                let card = self.card.clone();
                cx.spawn(async move |_, cx| {
                    let r = if canned { Ok("Screens: a canned gateway; nothing was tested.".to_string()) } else { cx.background_executor().spawn(async move { test_here(&status, as_root) }).await };
                    card.update(cx, |c, cx| c.set_test(Some(r), cx));
                })
                .detach();
            }
            Work::Apply(plan, page_pw) => {
                if self.settings_job.read(cx).is_running() {
                    return;
                }
                self.shown = Some(t!("Applying the gateway's settings").into());
                let names = format!("{}. {}", plan.names().join(", "), plan.restart_words(status.kind()));
                self.settings_job.update(cx, |job, cx| {
                    job.set_label("Applying the gateway's settings");
                    let mut steps = vec![
                        sentient_installer_core::progress::PlanStep::new("Applying the settings").detail(names).weight(3.),
                        sentient_installer_core::progress::PlanStep::new("Reading the settings back"),
                    ];
                    if page_pw.is_some() {
                        steps.push(sentient_installer_core::progress::PlanStep::new("Setting the page's password").detail(t!("Then signing in to the page with it")));
                    }
                    job.set_plan(steps);
                    job.set_on_page(true);
                    job.start_labelled(
                        move |sink| {
                            sink(sentient_installer_core::progress::Progress::Step { name: "Applying the settings".into() });
                            if canned {
                                // Screens: SPM_DEBUG_GATEWAY_APPLY_FAIL=refused|noconnect,
                                // the words of the two ways a new connection fails.
                                use sentient_installer_core::distro::gateway_docker as gd;
                                use sentient_installer_core::progress::Progress;
                                match std::env::var("SPM_DEBUG_GATEWAY_APPLY_FAIL").as_deref() {
                                    Ok("refused") => return Err(gd::unreachable_words("172.17.0.1", 1883, "127.0.0.1")),
                                    Ok("platform") => {
                                        use sentient_installer_core::gateway_settings::{SENTIENT_CONNECTION_OFFER, SentientConnectionOffer, platform_owns_words};
                                        sink(Progress::Step { name: "Checking the gateway connects to SENTIENT at 127.0.0.1:1883".into() });
                                        sink(Progress::Log { line: "Connected to SENTIENT at 127.0.0.1:1883.".into() });
                                        let offer = SentientConnectionOffer { typed_host: "127.0.0.1".into(), typed_port: 1883, write_host: "host.docker.internal".into(), sentient_host: "192.168.0.20".into(), sentient_port: 1883, token_sha256: None };
                                        sink(Progress::Warning { message: platform_owns_words("127.0.0.1:1883", "192.168.0.20", 1883, true), offer: serde_json::to_string(&offer).ok().map(|j| format!("{SENTIENT_CONNECTION_OFFER}{j}")) });
                                        sink(Progress::Done { message: "Applied and read back: Web page, Restart after a failure, Level before SENTIENT connects.".into() });
                                        return Ok(());
                                    }
                                    Ok("readback") => return Err("Applied, but the gateway reads back the host 192.168.0.20 (from the gateway's config file), not 127.0.0.1.".into()),
                                    Ok("noconnect") => {
                                        sink(Progress::Log { line: "127.0.0.1 is this machine: the gateway's container reaches it as host.docker.internal (172.17.0.1).".into() });
                                        sink(Progress::Step { name: "Checking the gateway connects to SENTIENT at 127.0.0.1:1883".into() });
                                        let why = ": 2026-11-21T16:40:54.258393Z  WARN gateway_core::uplink: uplink connection error; retrying in 30s error=I/O: Connection refused (os error 111)";
                                        sink(Progress::Log { line: format!("Not connected within 60 seconds{why}") });
                                        sink(Progress::Step { name: "Putting the previous connection back".into() });
                                        return Err(gd::no_connect_words("127.0.0.1:1883", true));
                                    }
                                    _ => {}
                                }
                                sink(Progress::Done { message: "Screens: a canned gateway; nothing was changed.".into() });
                                return Ok(());
                            }
                            let applied = if as_root {
                                let path = crate::updates::prefs_dir().join("gateway-apply.json");
                                let text = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
                                let _ = std::fs::create_dir_all(crate::updates::prefs_dir());
                                std::fs::write(&path, text).map_err(|e| t!("write {path}: {error}", path = path.display(), error = e))?;
                                let r = crate::rootjob::run(&gateways::one(id.as_deref(), vec!["gateway-apply".to_string(), path.display().to_string()]), &sink).map(|_| ());
                                let _ = std::fs::remove_file(&path);
                                r
                            } else {
                                many::on(id.as_deref(), || gs::apply(&sink, &status, &plan))
                            };
                            applied?;
                            // The page's own password, then a real sign-in with it.
                            if let Some(pw) = page_pw {
                                sink(sentient_installer_core::progress::Progress::Step { name: "Setting the page's password".into() });
                                let m = if as_root {
                                    crate::rootjob::run_with_input(&gateways::one(id.as_deref(), vec!["gateway-ui-password".to_string()]), Some(format!("{pw}\n").as_str()), &sink).map(|_| t!("The web page's password is set.").to_string())?
                                } else {
                                    many::on(id.as_deref(), || gs::set_password(&sentient_installer_core::gateway::status(), &pw))?
                                };
                                sink(sentient_installer_core::progress::Progress::Done { message: m });
                            }
                            Ok(())
                        },
                        cx,
                    )
                });
            }
            Work::Password(pw) => {
                if self.settings_job.read(cx).is_running() {
                    return;
                }
                self.shown = Some(t!("Changing the web page's password").into());
                self.settings_job.update(cx, |job, cx| {
                    job.set_label("Changing the gateway page's password");
                    job.set_plan(vec![sentient_installer_core::progress::PlanStep::new("Setting the password")]);
                    job.set_on_page(true);
                    job.start_labelled(
                        move |sink| {
                            sink(sentient_installer_core::progress::Progress::Step { name: "Setting the password".into() });
                            if canned {
                                sink(sentient_installer_core::progress::Progress::Done { message: "Screens: a canned gateway; nothing was changed.".into() });
                                return Ok(());
                            }
                            if as_root {
                                crate::rootjob::run_with_input(&gateways::one(id.as_deref(), vec!["gateway-ui-password".to_string()]), Some(format!("{pw}\n").as_str()), &sink).map(|_| ())
                            } else {
                                many::on(id.as_deref(), || gs::set_password(&status, &pw)).map(|m| sink(sentient_installer_core::progress::Progress::Done { message: m }))
                            }
                        },
                        cx,
                    )
                });
            }
        }
        cx.notify();
    }

    /// The settings job, in place of the card: running, or ended and not
    /// yet left with "Back to Gateway".
    fn settings_job_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let title = self.shown.clone()?;
        let job = self.settings_job.read(cx);
        if matches!(job.state(), JobState::Idle) {
            return None;
        }
        let this = cx.entity().downgrade();
        let back = crate::manager::jobview::back_button("gw-job-back", t!("Gateway"), move |_, cx| {
            this.update(cx, |p, cx| {
                p.shown = None;
                p.settings_job.update(cx, |j, cx| j.reset(cx));
                cx.notify();
            })
            .ok();
        });
        // SENTIENT kept its own saved connection: offer to save the typed one there.
        let update = crate::manager::sentient_connection::offer_of(job.warning()).map(|offer| {
            crate::manager::sentient_connection::button("gw-sc-update", crate::licence::Target::Local(crate::installation::InstallationRecord::load()), t!("this computer").into(), crate::manager::sentient_connection::GatewayAt::Local(self.id()), offer)
        });
        Some(crate::manager::jobview::JobView::new("gw-set-job", title, &self.settings_job).actions(std::iter::once(back).chain(update)).render(cx))
    }

    fn install(&mut self, offer: Offer, cx: &mut Context<Self>) {
        let settings = match self.form.settings(cx, cfg!(windows)) {
            Ok(s) => s,
            Err(e) => {
                self.problem = Some(e.into());
                return;
            }
        };
        // Windows has its service only.
        self.adding = false;
        let way = install_runs_as(cfg!(windows), &self.can, native_name(self.list.as_ref()).as_deref(), t!("this computer")).ok().and_then(|c| self.form.way(&c)).unwrap_or(RunsAs::Docker);
        self.problem = None;
        self.action = Some("install");
        self.clear_armed = true;
        self.job.update(cx, |job, cx| job.start("Installing the gateway", move |sink| install_here(&sink, &offer, &settings, way), cx));
    }

    /// "Install from local files": the file chosen is the form's version.
    fn choose_file(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let to = file_target(cfg!(windows), std::env::consts::ARCH, &self.can);
        choose_file(
            to,
            std::rc::Rc::new(move |r, cx| {
                me.update(cx, |p, cx| {
                    p.form.change(FormChange::File(r));
                    cx.notify();
                })
                .ok();
            }),
            cx,
        );
    }

    fn update_to(&mut self, id: Option<String>, offer: Offer, cx: &mut Context<Self>) {
        self.action = Some("update");
        let one = self.list.as_ref().and_then(|l| id.as_ref().and_then(|id| l.get(id))).map(|i| i.status.clone()).or_else(|| self.status.clone()).filter(|s| s.installed);
        let plan = update_plan(one.is_none(), one.map(|s| s.kind()).unwrap_or_default(), &offer.version);
        let plan = if offer.local.is_some() { steps_from_file(plan) } else { plan };
        self.job.update(cx, |job, cx| {
            job.set_plan(plan);
            job.set_cancellable();
            job.start("Updating the gateway", move |sink| update_here(&sink, &offer, id.as_deref()), cx)
        });
    }

    fn control(&mut self, id: Option<String>, action: &'static str, cx: &mut Context<Self>) {
        self.action = Some(action);
        self.job.update(cx, |job, cx| job.start(match action { "start" => "Starting the gateway", "stop" => "Stopping the gateway", "restart" => "Restarting the gateway", _ => "Changing the gateway" }, move |sink| control_here(&sink, id.as_deref(), action), cx));
    }

    /// "Manage it here": record the gateway as it is (nothing about it changes).
    fn adopt(&mut self, cx: &mut Context<Self>) {
        let id = self.id();
        self.action = Some("adopt");
        self.job.update(cx, |job, cx| {
            job.start("Taking over the gateway",
                move |sink| {
                    many::on(id.as_deref(), crate::gateway_record::adopt).map(|m| sink(sentient_installer_core::progress::Progress::Done { message: m }))
                },
                cx,
            )
        });
    }

    /// "Read its settings": the gateway's settings folder is closed to this
    /// account, so an administrator reads them (one password prompt; the
    /// root helper then serves the page's later reads for a while).
    fn read_as_admin(&mut self, cx: &mut Context<Self>) {
        let id = self.id();
        self.action = Some("read");
        self.job.update(cx, |job, cx| {
            job.start("Reading the gateway's settings",
                move |sink| {
                    let s = admin_read(id.as_deref())?;
                    sink(sentient_installer_core::progress::Progress::Done {
                        message: match (&s.host, s.port) {
                            (Some(h), Some(p)) => t!("Read as administrator: it sends to {host}:{port}.", host = h, port = p),
                            _ => t!("Read as administrator: it is not commissioned yet.").to_string(),
                        },
                    });
                    Ok(())
                },
                cx,
            )
        });
    }

    fn remove(&mut self, keep: bool, image: bool, cx: &mut Context<Self>) {
        let Some(status) = self.status.clone() else { return };
        let id = self.id();
        self.action = Some("remove");
        self.clear_armed = true;
        // One password prompt for all of it on Linux: a service, or a record
        // to clear, needs root.
        let as_root = cfg!(target_os = "linux") && !crate::rootjob::is_root() && (status.container.is_none() || self.record.as_ref().is_some_and(|r| r.is(&status)));
        self.job.update(cx, |job, cx| {
            job.start("Removing the gateway",
                move |sink| {
                    if as_root {
                        let mut args = vec!["gateway-remove".to_string()];
                        if !keep {
                            args.push("--delete-data".into());
                        }
                        if image {
                            args.push("--remove-image".into());
                        }
                        crate::rootjob::run(&gateways::one(id.as_deref(), args), &sink).map(|_| ())
                    } else {
                        let msg = many::on(id.as_deref(), || gateways::remove(&sink, keep, image))?;
                        sink(sentient_installer_core::progress::Progress::Done { message: msg });
                        Ok(())
                    }
                },
                cx,
            )
        });
    }

    /// "Take it over" (a container started outside the Platform Manager).
    fn take_over(&mut self, name: String, comment: bool, cx: &mut Context<Self>) {
        self.action = Some("takeover");
        // Its record (installation.json) is root's on Linux.
        let as_root = cfg!(target_os = "linux") && !crate::rootjob::is_root() && self.record.is_some();
        self.job.update(cx, |job, cx| {
            job.start("Taking over the gateway",
                move |sink| {
                    if as_root {
                        let mut args = vec!["gateway-take-over".to_string(), "--container".to_string(), name.clone()];
                        if !comment {
                            args.push("--warn-only".into());
                        }
                        crate::rootjob::run(&args, &sink).map(|_| ())
                    } else {
                        use sentient_installer_core::distro::gateway_docker::{take_over, ComposeChoice};
                        let msg = take_over(&sink, if comment { ComposeChoice::CommentOut } else { ComposeChoice::WarnOnly }, Some(&name))?;
                        gateways::moved(&name);
                        sink(sentient_installer_core::progress::Progress::Done { message: msg });
                        Ok(())
                    }
                },
                cx,
            )
        });
    }

    fn open_take_over(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.status.clone() else { return };
        let this = cx.entity().downgrade();
        let name = status.container.clone().unwrap_or_default();
        let n2 = name.clone();
        open_take_over_dialog(
            name,
            status.compose_dir.clone(),
            std::rc::Rc::new(move |comment, cx: &mut App| {
                this.update(cx, |p, cx| p.take_over(n2.clone(), comment, cx)).ok();
            }),
            cx,
        );
    }

    fn open_remove(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.status.clone() else { return };
        let this = cx.entity().downgrade();
        open_remove_dialog(
            RemoveTarget::of(&status, None).beside(self.list.as_ref()),
            std::rc::Rc::new(move |keep, image, cx: &mut App| {
                this.update(cx, |p, cx| p.remove(keep, image, cx)).ok();
            }),
            cx,
        );
    }
}

impl GatewayPage {
    /// The list shows: more than one, none opened, not adding.
    fn lists(&self) -> bool {
        !self.adding && self.open.is_none() && self.list.as_ref().is_some_and(|l| l.items.len() > 1)
    }

    /// The page's title row: Add gateway where one can be added, and the
    /// way back from one of several, or from the form.
    fn head(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> ui::ScrollPage {
        let one = t!("The Sentient Gateway on this computer: it collects data from the plant's devices and sends it to SENTIENT.");
        let l = self.list.clone().unwrap_or_default();
        let busy = self.job.read(cx).is_running();
        if l.items.is_empty() {
            return ui::page(theme, t!("Gateway"), one);
        }
        if self.adding || self.open.is_some() {
            let (title, sub) = match self.open.as_ref().and_then(|id| l.get(id)).filter(|_| !self.adding) {
                Some(i) => (i.name.clone(), gateway_list::kind_text(i).to_string()),
                None => (t!("Add gateway").to_string(), t!("The other gateways keep running.").to_string()),
            };
            return ui::page_headed(theme, ui::back_title(theme, "gw-back", title, sub, false, cx.listener(|p, _, _, cx| p.go(None, false, cx))));
        }
        // Windows runs one, as its service.
        if cfg!(windows) {
            return ui::page(theme, t!("Gateway"), one);
        }
        let add = gateway_list::add_button("gw-add", busy, cx.listener(|p, _, _, cx| p.go(None, true, cx)));
        if l.items.len() > 1 {
            ui::page_with(theme, t!("Gateways"), t!("They collect data from the plant's devices and send it to SENTIENT."), add)
        } else {
            ui::page_with(theme, t!("Gateway"), one, add)
        }
    }

    fn list_view(&self, page: ui::ScrollPage, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> ui::ScrollPage {
        let Some(l) = &self.list else { return page };
        let job = self.job.read(cx);
        let outcome = match (self.action, job.state()) {
            (Some(_), JobState::Done(m)) => Some((Tone::Good, m.clone())),
            (Some(_), JobState::Failed(m)) => Some((if job.was_cancelled() { Tone::Neutral } else { Tone::Bad }, m.clone())),
            _ => None,
        };
        let this = cx.entity().downgrade();
        let act: gateway_list::OnAct = std::rc::Rc::new(move |a, _, cx| {
            this.update(cx, |p, cx| p.act(a, cx)).ok();
        });
        let offer = self.offer(cx);
        page.child(gateway_list::card(theme, l, offer.as_ref(), cfg!(windows), job.is_running(), act).flex_shrink_0())
            .children(outcome.map(|(tone, m)| ui::outcome(theme, tone, m)))
            .children(l.legacy.as_ref().map(|n| div().text_sm().text_color(theme.muted_foreground).child(legacy_line(n, t!("this computer")))))
    }
}

/// What "Remove the Gateway…" removes, for its dialog: here or on a server.
#[derive(Clone)]
pub(crate) struct RemoveTarget {
    /// docker, service, process or windows-service.
    pub kind: String,
    pub name: String,
    pub image: Option<String>,
    pub volumes: Vec<String>,
    pub package: Option<String>,
    /// The server's name; None: this computer.
    pub server: Option<String>,
    /// Its name in the list, and how many others there are (they stay);
    /// whether another one runs the same image.
    pub title: Option<String>,
    pub others: usize,
    pub image_shared: bool,
}

impl RemoveTarget {
    pub fn of(s: &Status, server: Option<String>) -> Self {
        RemoveTarget {
            kind: s.kind().to_string(),
            name: s.container.clone().or_else(|| s.service.clone()).or_else(|| s.process.clone()).unwrap_or_else(|| "SentientGateway".into()),
            image: s.image.clone(),
            volumes: s.volumes.clone(),
            package: s.package.clone(),
            server,
            title: None,
            others: 0,
            image_shared: false,
        }
    }

    /// Among the gateways there are.
    pub fn beside(mut self, l: Option<&List>) -> Self {
        let Some(l) = l.filter(|l| l.items.len() > 1) else { return self };
        self.others = l.items.len() - 1;
        self.title = l.get(&self.name).map(|i| i.name.clone());
        self.image_shared = self.image.is_some() && l.items.iter().any(|i| i.id() != self.name && i.status.image == self.image);
        self
    }

    /// From a server's `gateway-status` line.
    pub fn of_remote(get: &dyn Fn(&str) -> String, server: String) -> Self {
        let kind = get("kind");
        let name = match kind.as_str() {
            "docker" => get("container"),
            "service" => get("service"),
            "process" => get("process"),
            _ => "SentientGateway".into(),
        };
        let some = |v: String| (!v.is_empty()).then_some(v);
        RemoveTarget {
            kind,
            name,
            image: some(get("image")),
            volumes: get("volumes").split(',').filter(|v| !v.is_empty()).map(str::to_string).collect(),
            package: some(get("package")),
            server: Some(server),
            title: None,
            others: 0,
            image_shared: false,
        }
    }

    /// What the removal does, in one sentence.
    fn what(&self) -> String {
        let name = &self.name;
        match (self.kind.as_str(), &self.server) {
            ("docker", None) => t!("The Docker container {name} is stopped and removed. A compose file it came from is not changed.", name = name),
            ("docker", Some(s)) => t!("The Docker container {name} is stopped and removed on {server}. A compose file it came from is not changed.", name = name, server = s),
            ("service", server) => match (&self.package, server) {
                (Some(p), None) => t!("The service {name} is stopped and disabled, and the package {package} is removed.", name = name, package = p),
                (Some(p), Some(s)) => t!("The service {name} is stopped and disabled, and the package {package} is removed on {server}.", name = name, package = p, server = s),
                (None, None) => t!("The service {name} is stopped and disabled, and its unit file and program are removed.", name = name),
                (None, Some(s)) => t!("The service {name} is stopped and disabled, and its unit file and program are removed on {server}.", name = name, server = s),
            },
            ("windows-service", None) => t!("The Windows service SentientGateway is stopped and the gateway is uninstalled.").to_string(),
            ("windows-service", Some(s)) => t!("The Windows service SentientGateway is stopped and the gateway is uninstalled on {server}.", server = s),
            (_, None) => t!("The gateway's program {name} is removed.", name = name),
            (_, Some(s)) => t!("The gateway's program {name} is removed on {server}.", name = name, server = s),
        }
    }

    /// Where its configuration and data are kept (the switch is off).
    fn kept_where(&self) -> String {
        match self.kind.as_str() {
            "docker" if !self.volumes.is_empty() => t!("Its volumes are kept: {volumes}. A new gateway container can use them again.", volumes = self.volumes.join(", ")),
            "docker" => t!("The container has no volumes: its configuration lives in the container and goes with it.").into(),
            "windows-service" => t!("Moved to a dated folder: ProgramData\\Sentient Gateway kept <date>.").into(),
            _ => t!("The configuration (/etc/sentient-gateway, with the platform's access token) and the local buffer (/var/lib/sentient-gateway) are moved to a dated folder: /var/backups/sentient-gateway-<date>-<time>.").into(),
        }
    }
}

/// "Remove the Gateway…": what goes, the "Delete its configuration and
/// data" switch (off), and for a container the image too (off). `on_ok(keep, image)`.
pub(crate) fn open_remove_dialog(target: RemoveTarget, on_ok: std::rc::Rc<dyn Fn(bool, bool, &mut App)>, cx: &mut App) {
    let title = match &target.title {
        Some(n) => t!("Remove {name}", name = n),
        None => t!("Remove the Sentient Gateway").to_string(),
    };
    let view = cx.new(|_| RemoveDialog { target, keep: true, image: false, on_ok });
    crate::modal::open(crate::modal::Modal { title: title.into(), body: view.into(), width: 520., icon: Some(gpui_kit::component::Icon::empty().path("icons/trash.svg")), on_close: None }, cx);
}

struct RemoveDialog {
    target: RemoveTarget,
    keep: bool,
    image: bool,
    on_ok: std::rc::Rc<dyn Fn(bool, bool, &mut App)>,
}

impl Render for RemoveDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let t = &self.target;
        let docker = t.kind == "docker";
        let ok = if self.keep { t!("Remove") } else { t!("Remove and delete the data") };
        let (keep, image) = (self.keep, self.image);
        let on_ok = self.on_ok.clone();
        v_flex()
            .gap_4()
            .child(div().text_sm().text_color(theme.muted_foreground).child(t.what()))
            .when(t.others > 0, |b| b.child(div().text_sm().text_color(theme.muted_foreground).child(format!("{} {}", t!("The other gateways keep running."), t!("Its device in SENTIENT stays.")))))
            .child(ui::switch_row(
                "gw-remove-data",
                t!("Delete its configuration and data"),
                !self.keep,
                false,
                self.keep.then(|| t.kept_where().into()),
                cx.listener(|d, v: &bool, _, cx| {
                    d.keep = !*v;
                    cx.notify();
                }),
            ))
            .when(docker && t.image.is_some() && !t.image_shared, |b| {
                b.child(ui::switch_row(
                    "gw-remove-image",
                    t!("Also remove the image {image}", image = t.image.clone().unwrap_or_default()),
                    self.image,
                    false,
                    None,
                    cx.listener(|d, v: &bool, _, cx| {
                        d.image = *v;
                        cx.notify();
                    }),
                ))
            })
            .when(!self.keep, |b| {
                b.child(ui::outcome(
                    &theme,
                    Tone::Bad,
                    if docker {
                        t!("Its volumes are deleted: the gateway's configuration, its access token and the data it buffered. This can't be undone.")
                    } else {
                        t!("Its configuration, its access token and the data it buffered are deleted. This can't be undone.")
                    },
                ))
            })
            .child(crate::modal::buttons(&theme, h_flex()
                    .gap(crate::ui::button_gap())
                    .justify_end()
                    .child(crate::ui::probed(crate::ui::button("gw-remove-cancel").outline().label(t!("Cancel")).on_click(|_, _, cx| crate::modal::close(cx))))
                    .child(crate::ui::probed(
                        crate::modal::danger_button(&theme, "gw-remove-ok", ok.into(), move |_, _, cx| {
                            crate::modal::close(cx);
                            on_ok(keep, image, cx);
                        }),
                    ))))
    }
}

/// "Take it over": a gateway container started outside the Platform Manager
/// (`name`, from the compose project in `compose_dir` when there is one)
/// becomes its own sentient-gateway. `on_ok` gets whether to comment out
/// its compose service (else the job only warns).
pub(crate) fn open_take_over_dialog(name: String, compose_dir: Option<String>, on_ok: std::rc::Rc<dyn Fn(bool, &mut App)>, cx: &mut App) {
    let view = cx.new(|_| TakeOverDialog { name, compose_dir, comment: true, on_ok });
    crate::modal::open(crate::modal::Modal { title: t!("Take over the gateway").into(), body: view.into(), width: 540., icon: Some(gpui_kit::component::Icon::empty().path("icons/link.svg")), on_close: None }, cx);
}

struct TakeOverDialog {
    name: String,
    compose_dir: Option<String>,
    comment: bool,
    on_ok: std::rc::Rc<dyn Fn(bool, &mut App)>,
}

impl Render for TakeOverDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::switch::Switch;
        let theme = cx.theme().clone();
        let comment = self.comment;
        let on_ok = self.on_ok.clone();
        let name = self.name.clone();
        v_flex()
            .gap_4()
            .child(div().text_sm().text_color(theme.muted_foreground).child(t!(
                "The container {name} is replaced by the Platform Manager's sentient-gateway, with the same image, settings, volumes, network and ports. Its configuration and buffered data stay in its volumes. From then on the Platform Manager updates it and changes its settings.",
                name = name
            )))
            .child(div().text_sm().text_color(theme.muted_foreground).child(t!("The gateway stops for a few seconds. If the new container does not start, {name} is put back as it was.", name = name)))
            .when_some(self.compose_dir.clone(), |b, dir| {
                b.child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .items_center()
                                .child(div().text_sm().child(t!("Comment out its service in the compose file")))
                                .child(ui::info(
                                    "gw-takeover-compose".into(),
                                    t!("The compose file in {dir} still starts {name}: docker compose up there would start a second gateway on the same volumes. Commented out, it no longer does; the file as it was is kept beside it (.spm-bak). Off: the file is not changed and the job says what to remove.", dir = dir, name = name).into(),
                                )),
                        )
                        .child(Switch::new("gw-takeover-comment").checked(comment).on_click(cx.listener(|d, v: &bool, _, cx| {
                            d.comment = *v;
                            cx.notify();
                        }))),
                )
            })
            .child(crate::modal::buttons(&theme, h_flex()
                    .gap(crate::ui::button_gap())
                    .justify_end()
                    .child(crate::ui::probed(crate::ui::button("gw-takeover-cancel").outline().label(t!("Cancel")).on_click(|_, _, cx| crate::modal::close(cx))))
                    .child(crate::ui::probed(crate::ui::button("gw-takeover-ok").primary().label(t!("Take over")).on_click(move |_, _, cx| {
                        crate::modal::close(cx);
                        on_ok(comment, cx);
                    })))))
    }
}

/// How the gateway runs, for "Runs as": a container also says who manages it.
pub(crate) fn runs_as(kind: &str, name: &str, managed: bool, recorded: bool) -> String {
    match kind {
        "docker" if managed => t!("Docker container {name}", name = name),
        "docker" if recorded => t!("Docker container {name}, managed here (it was installed outside the Platform Manager)", name = name),
        "docker" => t!("Docker container {name}, installed outside the Platform Manager", name = name),
        "service" if recorded => t!("Service {name}, managed here", name = name),
        "service" => t!("Service {name}", name = name),
        "process" => t!("A process ({name}), started outside a service", name = name),
        _ => t!("Windows service SentientGateway").to_string(),
    }
}

impl Render for GatewayPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Screens: SPM_DEBUG_SC_STATE opens Update in SENTIENT once the job
        // offers it.
        #[cfg(debug_assertions)]
        if std::env::var_os("SPM_DEBUG_SC_STATE").is_some() {
            static OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if let Some(offer) = crate::manager::sentient_connection::offer_of(self.settings_job.read(cx).warning()) {
                if !OPENED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    crate::manager::sentient_connection::open(crate::licence::Target::Local(None), t!("this computer").into(), crate::manager::sentient_connection::GatewayAt::Local(None), offer, window, cx);
                }
            }
        }
        self.form.apply_pending(window, cx);
        // Screens: the Take it over dialog open (SPM_DEBUG_GATEWAY_TAKEOVER,
        // on a canned gateway started outside, e.g. SPM_DEBUG_GATEWAY=compose).
        #[cfg(debug_assertions)]
        {
            static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if std::env::var_os("SPM_DEBUG_GATEWAY_TAKEOVER").is_some() && self.status.is_some() && !SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst) {
                self.open_take_over(cx);
            }
        }
        // Asked for on Status, once what this computer can run is known.
        if self.can.docker.is_some() && self.status.as_ref().is_some_and(|s| !s.installed) && take_ask_for_file() {
            self.choose_file(cx);
        }
        let theme = cx.theme().clone();
        let page = self.head(&theme, cx);
        let u = self.updates.read(cx);
        let newest = u.found.as_ref().map(|f| f.gateway.clone());
        // The offer is from an old release list (GitHub refused): said quietly.
        let stale = u.stale_note().filter(|_| matches!(newest, Some(Ok(Some(_)))));
        let channel = u.prefs.channel;
        let job = self.job.read(cx);
        let busy = job.is_running();

        // An update, with its steps and its Cancel, while it runs.
        if busy && self.action == Some("update") && job.cancel_token().is_some() {
            return page.child(crate::manager::jobview::JobView::new("gw-run", t!("Updating the gateway"), &self.job).render(cx));
        }
        if self.lists() {
            return self.list_view(page, &theme, cx);
        }
        let Some(status) = self.status.clone() else {
            return page.child(ui::panel(&theme).child(div().text_sm().text_color(theme.muted_foreground).child(t!("Looking for the gateway…"))));
        };
        let offer: Option<Offer> = match &newest {
            Some(Ok(Some(o))) => Some(o.clone()),
            _ => None,
        };
        let newer = offer
            .clone()
            .filter(|o| status.installed && status.version.as_deref().is_some_and(|v| sentient_installer_core::releases::is_newer(&o.version, v, false)));

        let recorded = self.record.as_ref().is_some_and(|r| r.is(&status));
        // Closed to this account (a native gateway's 0700 folder) and not
        // read as administrator yet.
        let unreadable = status.config_unreadable;
        // Someone else's gateway: a compose container, or a unit by hand.
        let outside = !status.managed && !recorded && status.kind() != "windows-service";
        // A container started outside the Platform Manager (recorded or
        // not): taken over, it becomes its own (Linux only).
        let take_over = !cfg!(windows) && status.kind() == "docker" && !status.managed;
        let controllable = status.kind() != "process";
        let outcome = match (self.action, job.state()) {
            (Some("adopt" | "remove" | "read" | "update" | "rename"), JobState::Done(m)) => Some((Tone::Good, m.clone())),
            (Some(_), JobState::Failed(m)) => Some((if job.was_cancelled() { Tone::Neutral } else { Tone::Bad }, m.clone())),
            _ => None,
        };
        // The older Python gateway beside the Rust one: one line.
        let legacy = status.legacy.clone().filter(|_| status.installed).map(|n| div().text_sm().text_color(theme.muted_foreground).child(legacy_line(&n, t!("this computer"))));
        let body = if !status.installed && status.legacy.is_some() && !self.adding {
            // The older Python gateway alone: offered as an update.
            let o = offer.clone();
            let why = o.as_ref().and_then(|o| gateway::offer_blocker(&status, o, cfg!(windows)));
            let looking = match &newest {
                Some(Err(e)) => Some(t!("Gateway updates: {error}", error = e)),
                Some(Ok(None)) => Some(t!("No gateway release on this channel.").to_string()),
                _ => None,
            };
            let this = cx.entity().downgrade();
            let o2 = o.clone();
            legacy_panel(
                &theme,
                "gw-older",
                status.legacy.as_deref().unwrap_or_default(),
                status.legacy_image.as_deref(),
                o.as_ref(),
                looking,
                why,
                busy,
                std::rc::Rc::new(move |_, cx: &mut App| {
                    if let Some(o) = o2.clone() {
                        this.update(cx, |p, cx| {
                            p.update_to(None, o, cx)
                        })
                        .ok();
                    }
                }),
            )
            .children(outcome.clone().map(|(tone, m)| ui::outcome(&theme, tone, m)))
        } else if status.installed && !self.adding {
            let item = self.id().and_then(|id| self.list.as_ref().and_then(|l| l.get(&id).cloned()));
            let renames = item.is_some();
            let (pill, tone) = if status.running { (t!("Running"), Tone::Good) } else { (t!("Stopped"), Tone::Bad) };
            ui::panel(&theme)
                .child(
                    h_flex()
                        .gap_3()
                        // A narrow window: "Open local page" goes to its own line.
                        .flex_wrap().justify_end()
                        .items_center()
                        .child(ui::product_logo(ui::Product::Gateway, 28.))
                        .child(div().font_weight(FontWeight::MEDIUM).child(item.as_ref().map(|i| i.name.clone()).unwrap_or_else(|| "Sentient Gateway".into())))
                        .child(ui::pill(&theme, tone, pill))
                        .children(crate::manager::gateway_settings::connected_pill(&theme, self.settings.as_ref(), status.running))
                        .child(div().flex_1())
                        .when_some(status.page_url.clone(), |r, url| {
                            r.child(crate::ui::button("gw-page").outline().label(t!("Open local page")).on_click(move |_, _, cx| ui::open_url(&url, cx)))
                        }),
                )
                .children(legacy)
                .child(ui::fact(&theme, t!("Version"), status.version.clone().unwrap_or_else(|| t!("unknown").into())))
                .children({
                    let need = self.updates.read(cx).found.as_ref().and_then(|f| needed(&f.compatibility, &self.sentient, status.host.as_deref().unwrap_or_default()));
                    status.version.as_deref().and_then(|v| older_note(&theme, need.as_ref(), v))
                })
                .child(match (&status.host, status.port) {
                    (Some(h), Some(p)) => ui::fact(&theme, t!("Sends to"), format!("{h}:{p}")),
                    (Some(h), None) => ui::fact(&theme, t!("Sends to"), h.clone()),
                    _ if unreadable => ui::fact_help(&theme, t!("Sends to"), t!("Readable by an administrator only"), unreadable_help()),
                    _ => ui::fact(&theme, t!("Sends to"), t!("Not commissioned (set the platform on its local page)")),
                })
                .child(ui::fact(&theme, t!("Runs as"), runs_as(status.kind(), &RemoveTarget::of(&status, None).name, status.managed, recorded)))
                .children(self.settings.as_ref().and_then(|s| s.as_ref().ok()).and_then(|s| {
                    let path = shown_config_path(&s.config_path.clone()?);
                    let n = s.connectors.len();
                    Some(ui::fact(&theme, t!("Configuration"), if n == 1 { t!("{path} · 1 connector", path = path) } else { t!("{path} · {n} connectors", path = path, n = n) }))
                }))
                .when_some(status.compose_dir.clone(), |p, dir| {
                    p.child(ui::fact(&theme, t!("Compose"), match &status.compose_project {
                        Some(proj) => t!("{project}, in {dir}", project = proj, dir = dir),
                        None => dir,
                    }))
                })
                .when(!status.volumes.is_empty(), |p| p.child(ui::fact(&theme, t!("Volumes"), status.volumes.join(", "))))
                .child(match status.page_url.clone() {
                    Some(url) => ui::fact(&theme, t!("Web page"), url),
                    None if unreadable => ui::fact_help(&theme, t!("Web page"), t!("Not known"), t!("Nothing answers on its usual address (127.0.0.1:8642). Its settings may name another one: they are readable by an administrator only.")),
                    None => ui::fact_help(&theme, t!("Web page"), t!("Off"), page_off_help(status.kind())),
                })
                .child(match (&newer, &newest) {
                    (Some(o), _) => {
                        ui::fact_help(&theme, t!("Update available"), offer_line(o), {
                                let mut t = if status.managed { t!("The configuration and the web page's password are kept.").to_string() } else { String::new() };
                                if !o.notes.is_empty() {
                                    if !t.is_empty() {
                                        t.push_str("\n\n");
                                    }
                                    t.push_str(&o.notes);
                                }
                                if t.is_empty() { t!("What's in it: see the gateway's change log.").to_string() } else { t }
                            })
                            .into_any_element()
                    }
                    (None, Some(Err(e))) => div().text_sm().text_color(theme.muted_foreground).child(t!("Gateway updates: {error}", error = e)).into_any_element(),
                    // Up to date only against a known version.
                    (None, Some(Ok(_))) if status.version.is_none() => div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(t!("Its version is not known, so updates cannot be checked."))
                        .into_any_element(),
                    (None, Some(Ok(_))) => div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(t!("Up to date on the {channel} channel.", channel = crate::i18n::tr_dyn(channel.label())))
                        .into_any_element(),
                    (None, None) => div().text_sm().text_color(theme.muted_foreground).child(t!("Looking for gateway updates…")).into_any_element(),
                })
                .children({
                    let this = cx.entity().downgrade();
                    let log_id = self.id();
                    let act = |action: &'static str| -> std::rc::Rc<dyn Fn(&mut Window, &mut App)> {
                        let this = this.clone();
                        std::rc::Rc::new(move |_, cx| {
                            this.update(cx, |p, cx| p.control(p.id(), action, cx)).ok();
                        })
                    };
                    let running = Some(crate::manager::status::Running { serving: status.running, any_up: status.running });
                    let update = newer.clone().map(|o| {
                        let why = gateway::offer_blocker(&status, &o, cfg!(windows));
                        let button = crate::ui::button("gw-update").primary().label(t!("Update to {version}", version = o.version)).disabled(busy || why.is_some()).on_click(cx.listener(move |p, _, _, cx| p.update_to(p.id(), o.clone(), cx)));
                        // A disabled button carries its reason as a tooltip.
                        match why {
                            Some(why) => div().id("gw-update-why").child(button).tooltip(crate::ui::tooltip(why)).into_any_element(),
                            None => button.into_any_element(),
                        }
                    });
                    let services = if controllable { crate::manager::status::service_buttons(&theme, "gw-", busy, running, t!("Stop"), act("start"), act("restart"), act("stop")) } else { Vec::new() };
                    ui::card_actions(
                        &theme,
                        h_flex()
                            .gap(crate::ui::button_gap())
                            .flex_wrap()
                            // A wrapped line ends at the right too.
                            .justify_end()
                            .items_center()
                            .child(crate::ui::probed(crate::ui::button("gw-remove").danger().label(t!("Remove")).disabled(busy).on_click(cx.listener(|p, _, _, cx| p.open_remove(cx)))))
                            .when(renames, |r| r.child(crate::ui::probed(crate::ui::button("gw-rename").outline().label(t!("Rename")).disabled(busy).on_click(cx.listener(|p, _, window, cx| p.open_rename(window, cx))))))
                            .when(unreadable, |r| {
                                r.child(crate::ui::probed(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(crate::ui::button("gw-read").outline().label(t!("Read its settings")).disabled(busy).on_click(cx.listener(|p, _, _, cx| p.read_as_admin(cx))))
                                        .child(ui::info("gw-read-help".into(), unreadable_help().into())),
                                ))
                            })
                            .when(take_over, |r| {
                                r.child(crate::ui::probed(
                                    h_flex().gap_1().items_center().child(crate::ui::button("gw-takeover").outline().label(t!("Take over")).disabled(busy).on_click(cx.listener(|p, _, _, cx| p.open_take_over(cx)))).child(ui::info(
                                        "gw-takeover-help".into(),
                                        take_over_help().into(),
                                    )),
                                ))
                            })
                            .when(outside && !take_over, |r| {
                                r.child(crate::ui::probed(
                                    h_flex().gap_1().items_center().child(crate::ui::button("gw-adopt").outline().label(t!("Take over")).disabled(busy).on_click(cx.listener(|p, _, _, cx| p.adopt(cx)))).child(ui::info(
                                        "gw-adopt-help".into(),
                                        t!("Records this gateway as the one the Platform Manager manages: it lists it, starts and stops it, and offers its removal. Nothing about it changes: the container, its compose file and its volumes stay as they are.").into(),
                                    )),
                                ))
                            })
                            .child(crate::ui::probed(crate::manager::status::logs_button("gw-", move |_, _, cx| {
                                crate::logsource::request_gateway(log_id.clone());
                                cx.refresh_windows();
                            })))
                            .children(services.into_iter().map(crate::ui::probed))
                            .children(update.map(crate::ui::probed)),
                    )
                })
                .children(outcome.clone().map(|(tone, m)| ui::outcome(&theme, tone, m)))
                .children(stale.clone().map(|n| div().text_size(px(13.)).text_color(theme.muted_foreground).child(n)))
        } else {
            let o = offer.clone();
            let list = self.list.clone().unwrap_or_default();
            let more = !list.items.is_empty();
            let runs = install_runs_as(cfg!(windows), &self.can, native_name(self.list.as_ref()).as_deref(), t!("this computer"));
            let way = runs.as_ref().ok().and_then(|c| self.form.way(c));
            let versions = self.updates.read(cx).found.as_ref().map(|f| installable(&f.gateway_versions, cfg!(windows), way, &self.can)).unwrap_or_default();
            let o = self.form.version(&versions).or(o);
            let need = self.updates.read(cx).found.as_ref().and_then(|f| needed(&f.compatibility, &self.sentient, &self.form.host_now(cx)));
            let blocker = install_blocker(cfg!(windows), &runs, way, &self.can, o.as_ref(), t!("this computer"));
            let me = cx.entity().downgrade();
            let ready = self.form.ready(&list, way, cx);
            let missing = self.form.missing(&list, way, cx);
            let on_change: OnChange = std::rc::Rc::new(move |c, cx: &mut App| {
                me.update(cx, |p, cx| {
                    p.form.change(c);
                    cx.notify();
                })
                .ok();
            });
            ui::panel(&theme)
                .child(ui::product_head(ui::Product::Gateway, t!("Sentient Gateway"), (!more).then(|| ui::pill(&theme, Tone::Neutral, t!("Not installed")))).child(self.form.import_button(on_change.clone())))
                .child(self.form.fields(&theme, cfg!(windows), None, runs.ok(), &versions, need, &list, cx, on_change))
                .children(outcome.clone().map(|(tone, m)| ui::outcome(&theme, tone, m)))
                .children(self.problem.clone().map(|p| ui::outcome(&theme, Tone::Bad, p)))
                .children(ui::card_actions(&theme, {
                    // No release known (no internet, or still looking): a
                    // file at hand can be installed all the same.
                    let text = match (&o, &newest) {
                        (Some(_), _) => blocker.clone().or(missing),
                        (None, Some(Err(e))) => Some(t!("The gateway releases could not be read: {error}", error = e)),
                        (None, Some(Ok(_))) => Some(t!("No gateway release on this channel.").to_string()),
                        (None, None) => Some(t!("Looking for the newest gateway…").to_string()),
                    };
                    h_flex()
                        .w_full()
                        .gap(crate::ui::button_gap())
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        // What is missing, or why Install is off.
                        .child(div().flex_1().min_w(px(200.)).text_sm().text_color(theme.muted_foreground).children(text).children(stale.clone().map(|n| div().text_size(px(13.)).child(n))))
                        .when(more, |r| r.child(crate::ui::probed(crate::ui::button("gw-add-cancel").outline().label(t!("Cancel")).on_click(cx.listener(|p, _, _, cx| p.go(None, false, cx))))))
                        .child(local_files_button("gw-local", busy, cx.listener(|p, _, _, cx| p.choose_file(cx))))
                        .child(crate::ui::probed(
                            crate::ui::button("gw-install")
                                .primary()
                                .label(t!("Install"))
                                .disabled(busy || blocker.is_some() || !ready || o.is_none())
                                .on_click(cx.listener(move |p, _, _, cx| {
                                    if let Some(o) = o.clone() {
                                        p.install(o, cx);
                                    }
                                })),
                        ))
                }))
        };

        let below = if status.installed && !self.adding {
            match self.settings_job_view(cx) {
                Some(v) => Some(v.into_any_element()),
                None => {
                    let url = crate::manager::gateway_settings::sentient_page(self.sentient_url.as_deref(), status.host.as_deref(), &[]);
                    let settings = self.settings.clone();
                    let busy = busy || self.settings_job.read(cx).is_running();
                    self.card.update(cx, |c, _| c.feed(settings, url, busy));
                    Some(self.card.clone().into_any_element())
                }
            }
        } else {
            None
        };
        page.child(body.flex_shrink_0()).children(below)
    }
}

/// The gateway's install form, here and on a server: the platform it
/// sends to, the gateway device's access token (masked, with its show
/// toggle), the local page's password where the gateway has one (Windows),
/// and how it will run. Its values are read once for the install; after a
/// removal it is cleared ([`InstallForm::clear`]), so an old token is never
/// offered again.
pub(crate) struct InstallForm {
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub token: Entity<InputState>,
    pub password: Entity<InputState>,
    pub password2: Entity<InputState>,
    /// Its name among the gateways there, and its local page's port (Linux).
    pub name: Entity<InputState>,
    pub page: Entity<InputState>,
    /// The name and port to put in at the next draw ([`InstallForm::prepare`]).
    prepared: bool,
    names: Option<(String, u16)>,
    default_host: String,
    default_port: String,
    /// "Runs as" as picked (None: the first one offered).
    pick: Option<RunsAs>,
    /// The version picked (None: the newest).
    version: Option<String>,
    /// A file at hand instead of a release ("Install from local files").
    file: Option<sentient_installer_core::gateway_file::LocalFile>,
    /// A compose file read ([`import_compose`]): its values go in the
    /// fields at the next draw, and what is said about it.
    import: Option<Connection>,
    imported: Option<(Tone, SharedString)>,
    /// Cleared at the next draw (InputState needs the window).
    clear_pending: bool,
}

/// What [`InstallForm::clear`] puts in each field: the defaults for the
/// platform, nothing in the token and the passwords.
pub(crate) fn cleared_values(default_host: &str, default_port: &str) -> [(&'static str, String); 5] {
    [("host", default_host.to_string()), ("port", default_port.to_string()), ("token", String::new()), ("password", String::new()), ("password2", String::new())]
}

/// Whether a job's new state clears the install form: a removal or an
/// install of the gateway (`clearing`) that went through. A failed install
/// keeps what was typed, for another try.
pub(crate) fn clears_form(clearing: bool, state: &JobState) -> bool {
    clearing && matches!(state, JobState::Done(_))
}

/// A server's job that clears its install form when it went through
/// ([`clears_form`]): the gateway's removal or install.
pub(crate) fn job_clears_form(args: &[String]) -> bool {
    matches!(gateways::inner(args).first().map(String::as_str), Some("gateway-remove" | "gateway-install" | "gateway-install-native" | "gateway-add"))
}

/// The (i) beside "Take it over", in the language shown.
pub(crate) fn take_over_help() -> &'static str {
    t!("This container was started outside the Platform Manager (by a compose file or by hand), so updates and settings go through the way it was started. Taken over, it runs as the Platform Manager's sentient-gateway with the same settings and data, and the Platform Manager updates it and changes its settings.")
}

/// The (i) beside "Take it over" in English ([`take_over_help`] is the
/// translated one).
pub(crate) const TAKE_OVER_HELP: &str = "This container was started outside the Platform Manager (by a compose file or by hand), so updates and settings go through the way it was started. Taken over, it runs as the Platform Manager's sentient-gateway with the same settings and data, and the Platform Manager updates it and changes its settings.";

/// The (i) on a server's token: where it goes, in the language shown.
#[allow(dead_code)]
pub(crate) fn remote_token_help() -> &'static str {
    t!("It travels to the server over the encrypted SSH connection and is written there to a file only root can read. It is not kept on this computer.")
}

/// The (i) on a server's token: where it goes (English; [`remote_token_help`]
/// is the translated one).
pub(crate) const REMOTE_TOKEN_HELP: &str = "It travels to the server over the encrypted SSH connection and is written there to a file only root can read. It is not kept on this computer.";

impl InstallForm {
    /// `host` empty: a placeholder asks for SENTIENT's address.
    pub fn new(host: &str, port: u16, window: &mut Window, cx: &mut App) -> Self {
        let h = host.to_string();
        let host_input = cx.new(|cx| {
            let i = InputState::new(window, cx).placeholder(t!("SENTIENT's address, as the gateway reaches it"));
            if h.is_empty() { i } else { i.default_value(h.clone()) }
        });
        let port_input = cx.new(|cx| InputState::new(window, cx).default_value(port.to_string()));
        let token = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t!("From SENTIENT: the gateway device, Manage credentials")));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t!("8 characters or more")));
        let password2 = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t!("Again")));
        let name = cx.new(|cx| InputState::new(window, cx));
        let page = cx.new(|cx| InputState::new(window, cx));
        Self { name, page, prepared: false, names: None, host: host_input, port: port_input, token, password, password2, default_host: host.to_string(), default_port: port.to_string(), pick: None, version: None, file: None, import: None, imported: None, clear_pending: false }
    }

    /// How the install runs the gateway: as picked, while it is still
    /// offered, else the first one offered (None: Windows).
    pub fn way(&self, offered: &InstallRunsAs) -> Option<RunsAs> {
        // A file runs it one way.
        if let Some(f) = &self.file {
            return f.runs_as();
        }
        self.pick.filter(|w| offered.ways.contains(w)).or_else(|| offered.ways.first().copied())
    }

    /// The version to install: as picked, while it is still offered, else
    /// the newest one offered.
    pub fn version(&self, offered: &[Offer]) -> Option<Offer> {
        if let Some(f) = &self.file {
            return Some(Offer::of_file(f.clone()));
        }
        self.version.as_ref().and_then(|v| offered.iter().find(|o| o.version == *v)).or_else(|| offered.first()).cloned()
    }

    pub fn change(&mut self, c: FormChange) {
        match c {
            FormChange::RunsAs(w) => self.pick = Some(w),
            FormChange::Version(v) => self.version = Some(v),
            FormChange::File(Ok(f)) => (self.file, self.imported) = (Some(f), None),
            FormChange::File(Err(why)) => self.imported = Some((Tone::Bad, why.into())),
            FormChange::NoFile => self.file = None,
            FormChange::Compose(name, read) => {
                self.imported = Some(import_note(&name, &read));
                self.import = read.ok().flatten();
                // The version the file names, when it is one offered.
                if let Some(v) = self.import.as_ref().and_then(|c| c.version.clone()) {
                    self.version = Some(v);
                }
            }
        }
    }

    pub fn host_now(&self, cx: &App) -> String {
        Self::value(&self.host, cx)
    }

    /// Every input, for the page's subscriptions.
    pub fn inputs(&self) -> [&Entity<InputState>; 7] {
        [&self.host, &self.port, &self.token, &self.password, &self.password2, &self.name, &self.page]
    }

    /// The name and the page port to start with, once: a first gateway is
    /// "Sentient Gateway", a further one is named by the person; the port
    /// is the next free one there.
    pub fn prepare(&mut self, list: &List) {
        if !std::mem::replace(&mut self.prepared, true) {
            self.names = Some((if list.items.is_empty() { "Sentient Gateway".into() } else { String::new() }, if list.next_port == 0 { gateway::UI_PORT } else { list.next_port }));
        }
    }

    /// Ready for another gateway ([`InstallForm::prepare`] again).
    pub fn unprepare(&mut self) {
        self.prepared = false;
    }

    /// What the form has that a gateway in `list` has already: about its
    /// name, its token, its page's port.
    fn clashes(&self, list: &List, way: Option<RunsAs>, cx: &App) -> [Option<String>; 3] {
        let name = Self::value(&self.name, cx);
        let taken = way.is_some() && !name.is_empty() && list.name_taken(&name, None);
        let token = Self::value(&self.token, cx);
        let hash = (!token.is_empty()).then(|| gs::sha256_hex(&token));
        let same = list.items.iter().find(|i| hash.is_some() && i.more.token_sha256 == hash);
        let port = Self::value(&self.page, cx).parse::<u16>().ok();
        let on = way.and(list.items.iter().find(|i| port.is_some() && i.status.page_port() == port));
        [
            taken.then(|| t!("A gateway here already has this name.").to_string()),
            same.map(|i| t!("{name} already uses this access token. Use the token of another gateway device.", name = i.name)),
            on.map(|i| t!("{name} already uses this port. {port} is free.", name = i.name, port = list.next_port)),
        ]
    }

    /// Everything is filled in and nothing clashes.
    pub fn ready(&self, list: &List, way: Option<RunsAs>, cx: &App) -> bool {
        // Windows, or nothing to install with: as before.
        way.is_none() || (self.clashes(list, way, cx).iter().all(Option::is_none) && (1..=60).contains(&Self::value(&self.name, cx).chars().count()) && !Self::value(&self.token, cx).is_empty() && Self::value(&self.page, cx).parse::<u16>().is_ok_and(|p| p > 0))
    }

    fn value(state: &Entity<InputState>, cx: &App) -> String {
        state.read(cx).value().trim().to_string()
    }

    /// The install's settings, or what is wrong in the form. `page_password`:
    /// the gateway has a local page password to set here (Windows).
    pub fn settings(&self, cx: &App, page_password: bool) -> Result<Settings, String> {
        let port: u16 = match Self::value(&self.port, cx).parse() {
            Ok(p) if p > 0 => p,
            _ => return Err(t!("The MQTT port is a number from 1 to 65535.").into()),
        };
        let host = Self::value(&self.host, cx);
        let token = Self::value(&self.token, cx);
        if host.is_empty() || token.is_empty() {
            return Err(t!("Enter the SENTIENT host and the gateway device's access token.").into());
        }
        let (p1, p2) = (Self::value(&self.password, cx), Self::value(&self.password2, cx));
        if page_password && (!p1.is_empty() || !p2.is_empty()) {
            if p1.len() < 8 {
                return Err(t!("The local page's password needs 8 characters or more.").into());
            }
            if p1 != p2 {
                return Err(t!("The two passwords differ.").into());
            }
        }
        let name = Self::value(&self.name, cx);
        let page_port = Self::value(&self.page, cx).parse::<u16>().ok().filter(|p| *p > 0 && !page_password);
        Ok(Settings { host, port, token, ui_password: if page_password { p1 } else { String::new() }, name, page_port })
    }

    /// Empty the token and the passwords and put the platform back to its
    /// default, at the next draw ([`InstallForm::apply_clear`]).
    pub fn clear(&mut self) {
        self.clear_pending = true;
    }

    /// The draw that follows [`InstallForm::clear`] or a compose file's
    /// import: its values over the fields (one it does not give stays).
    pub fn apply_pending(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(c) = self.import.take() {
            for (input, v) in [(&self.host, c.host), (&self.port, c.port.map(|p| p.to_string())), (&self.token, c.token)] {
                if let Some(v) = v {
                    input.update(cx, |s, cx| s.set_value(v, window, cx));
                }
            }
        }
        if let Some((name, port)) = self.names.take() {
            self.name.update(cx, |s, cx| s.set_value(name, window, cx));
            self.page.update(cx, |s, cx| s.set_value(port.to_string(), window, cx));
        }
        if !std::mem::take(&mut self.clear_pending) {
            return;
        }
        (self.version, self.file, self.imported, self.prepared) = (None, None, None, false);
        let values = cleared_values(&self.default_host, &self.default_port);
        for (input, (_, v)) in self.inputs().into_iter().zip(values) {
            input.update(cx, |s, cx| s.set_value(v, window, cx));
        }
    }

    /// "Import docker-compose.yml", at the right end of the card's heading.
    pub fn import_button(&self, on_change: OnChange) -> Div {
        h_flex()
            .ml_auto()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .child(ui::info("gw-compose-help".into(), t!("The file from the gateway's Launch command in SENTIENT (Gateways). Its host, port and access token are filled in here; nothing is installed until you press Install.").into()))
            .child(ui::probed(crate::ui::button("gw-compose").outline().label(t!("Import docker-compose.yml")).on_click(move |_, _, cx| import_compose(on_change.clone(), cx))))
    }

    /// What is still missing before Install can run (the foot says it).
    pub fn missing(&self, list: &List, way: Option<RunsAs>, cx: &App) -> Option<String> {
        if Self::value(&self.host, cx).is_empty() || Self::value(&self.token, cx).is_empty() {
            return Some(t!("Enter the SENTIENT host and the gateway device's access token.").into());
        }
        if way.is_some() && Self::value(&self.name, cx).is_empty() {
            return Some(t!("Give the gateway a name of up to 60 characters.").into());
        }
        // A clash is said under its group.
        (!self.ready(list, way, cx) && self.clashes(list, way, cx).iter().all(Option::is_none)).then(|| t!("Check the port and the name.").into())
    }

    /// The fields in two groups, label left and field right: the connection
    /// to SENTIENT (host, port, the device's access token) and the gateway
    /// itself ("Runs as" with what the computer can run (`runs_as`), a
    /// choice when there are two ways, else the one; the version, one of
    /// `versions` ([`installable`]), against what the SENTIENT it goes to
    /// needs (`need`); its name; its page's port, or on Windows its
    /// password (`page_password`)). `token_help`: more for the token's (i).
    #[allow(clippy::too_many_arguments)]
    pub fn fields(&self, theme: &gpui_kit::component::Theme, page_password: bool, token_help: Option<&'static str>, runs_as: Option<InstallRunsAs>, versions: &[Offer], need: Option<Need>, list: &List, cx: &App, on_change: OnChange) -> Div {
        use ui::SettingRow;
        let way = runs_as.as_ref().and_then(|r| self.way(r));
        let [name_taken, token_taken, port_taken] = self.clashes(list, way, cx);
        let bad = |m: Option<String>| m.map(|m| ui::outcome(theme, Tone::Bad, m).into_any_element());
        // A field as wide as the control column, a number's narrow one.
        let wide = |input: Input| ui::probed_input(input).w(px(if ui::stacked() { ui::FIELD_W } else { ui::FIELD_W + ui::COL_GAP + ui::CURRENT_W }));
        let short = |input: Input| ui::probed_input(input).w(px(96.));
        let token_about = t!("The gateway reads devices next to this computer. In SENTIENT, add a gateway device and copy its access token (Manage credentials).");
        let connection = vec![
            SettingRow::wide(t!("SENTIENT host"), None, wide(Input::new(&self.host))),
            SettingRow::wide(t!("MQTT port"), None, short(Input::new(&self.port))),
            SettingRow::wide(t!("Device access token"), Some(token_help.map_or_else(|| token_about.to_string(), |h| format!("{token_about}\n\n{h}"))), wide(Input::new(&self.token).mask_toggle())),
        ];
        let mut rows = Vec::new();
        let runs_name = match way {
            Some(RunsAs::Native) => Some(t!("Service {name}", name = many::NATIVE_ID)),
            Some(RunsAs::Docker) => Some(t!("Docker container {name}", name = many::container_for(&Self::value(&self.name, cx)))),
            None => None,
        };
        if let Some(runs) = runs_as {
            let value = if self.file.is_some() {
                ui::row_text(match way {
                    Some(RunsAs::Native) => t!("Native service"),
                    Some(RunsAs::Docker) => t!("Docker container"),
                    None => t!("Windows service SentientGateway"),
                })
                .into_any_element()
            } else if let Some(why) = runs.native_off.clone() {
                // One is native already: shown, and why it is off.
                h_flex()
                    .child(ui::seg_track(theme).child(ui::seg_item_off(theme, "gw-runs-native", t!("Native service"), ui::info("gw-runs-native-why".into(), why.into()))).child(ui::seg_item(theme, "gw-runs-docker", t!("Docker container"), true)))
                    .into_any_element()
            } else if runs.ways.len() > 1 {
                let now = self.way(&runs);
                let track = runs.ways.iter().fold(ui::seg_track(theme), |t, w| {
                    let (w, on_change) = (*w, on_change.clone());
                    let (id, name) = match w {
                        RunsAs::Native => ("gw-runs-native", t!("Native service")),
                        RunsAs::Docker => ("gw-runs-docker", t!("Docker container")),
                    };
                    t.child(ui::seg_item(theme, id, name, now == Some(w)).on_click(move |_, _, cx| on_change(FormChange::RunsAs(w), cx)))
                });
                h_flex().child(track).into_any_element()
            } else {
                ui::row_text(runs.value).into_any_element()
            };
            rows.push(SettingRow::wide(t!("Runs as"), Some(runs.help), value));
        }
        if let Some(f) = &self.file {
            // The file is the version: its name, and whether it could be
            // checked; the cross goes back to the releases.
            let clear = on_change.clone();
            rows.push(SettingRow {
                desc: Some(if f.checked { t!("Checked against the checksum file beside it.").into() } else { t!("No checksum file lies beside it, so the file could not be checked.").into() }),
                ..SettingRow::wide(
                    t!("Version"),
                    None,
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(ui::row_text(format!("{} · {}", f.version, f.file_name())).min_w_0())
                        .child(ui::probed(crate::ui::button("gw-file-clear").ghost().icon(gpui_kit::component::IconName::Close).tooltip(t!("Install a release instead")).on_click(move |_, _, cx| clear(FormChange::NoFile, cx)))),
                )
            });
        } else if let Some(chosen) = self.version(versions) {
            let items: Vec<(String, String, bool)> = versions.iter().map(|o| (o.version.clone(), version_label(o, need.as_ref()), o.version == chosen.version)).collect();
            let about = install_about(page_password, way, &chosen.version);
            let help = need.as_ref().map_or_else(|| about.clone(), |n| format!("{about}\n\n{}", need_text(n)));
            let menu = ui::fitted_dropdown("gw-version", crate::ui::button("gw-version").outline().label(chosen.version.clone()).dropdown_caret(true), move |menu, _, _| {
                items.iter().fold(menu, |menu, (v, label, checked)| {
                    let (v, on_change) = (v.clone(), on_change.clone());
                    menu.item(PopupMenuItem::new(label.clone()).checked(*checked).on_click(move |_, _, cx| on_change(FormChange::Version(v.clone()), cx)))
                })
            });
            rows.push(SettingRow::wide(t!("Version"), Some(help), menu));
        }
        if let Some(runs) = runs_name {
            rows.push(SettingRow { desc: Some(runs), ..SettingRow::wide(t!("Name"), None, wide(Input::new(&self.name))) });
            rows.push(SettingRow::wide(t!("Local page port"), Some(t!("The port of the gateway's own web page.").to_string()), short(Input::new(&self.page))));
        }
        if page_password {
            rows.push(SettingRow::wide(t!("Local page password"), None, wide(Input::new(&self.password).mask_toggle())));
            rows.push(SettingRow::wide(t!("Again"), None, wide(Input::new(&self.password2).mask_toggle())));
        }
        let older = self.version(versions).and_then(|o| older_note(theme, need.as_ref(), &o.version)).map(IntoElement::into_any_element);
        v_flex()
            // Edge to edge in the card, as the settings cards' groups.
            .mx(px(-ui::CARD_PX))
            .border_t_1()
            .border_color(theme.border)
            .children(self.imported.clone().map(|(tone, m)| div().px(px(18.)).pt(px(12.)).child(ui::outcome(theme, tone, m))))
            .child(ui::group(theme, t!("Connection to SENTIENT"), connection, bad(token_taken).into_iter().collect(), cx))
            .child(ui::group(theme, t!("Gateway"), rows, bad(name_taken).into_iter().chain(bad(port_taken)).chain(older).collect(), cx))
    }
}

/// A change in the install form that is not typed.
pub(crate) enum FormChange {
    RunsAs(RunsAs),
    Version(String),
    /// A gateway file chosen, read and found to fit; or why not.
    File(Result<sentient_installer_core::gateway_file::LocalFile, String>),
    /// A release again.
    NoFile,
    /// A compose file's name and what was read of it: its connection, None
    /// when it has no gateway, or why the file could not be read.
    Compose(String, Result<Option<Connection>, String>),
}

pub(crate) type OnChange = std::rc::Rc<dyn Fn(FormChange, &mut App)>;

/// Choose SENTIENT's docker-compose.yml on this computer (also for a server:
/// SENTIENT's page saved it here) and read its connection.
fn import_compose(on_change: OnChange, cx: &mut App) {
    // Screens: the file named, without the desktop's chooser.
    let canned = std::env::var_os("SPM_DEBUG_GATEWAY_COMPOSE").filter(|_| cfg!(debug_assertions)).map(std::path::PathBuf::from);
    let start = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| std::path::PathBuf::from(h).join("Downloads")).filter(|d| d.is_dir());
    let rx = canned.is_none().then(|| {
        crate::chooser::open(
            cx,
            crate::chooser::Ask { title: t!("Choose the compose file"), start: start.as_deref(), directory: false },
            PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(t!("Use this file").into()) },
        )
    });
    cx.spawn(async move |cx| {
        let path = match rx {
            None => canned,
            Some(rx) => match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            },
        };
        let Some(path) = path else { return };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let read = cx.background_executor().spawn(async move { read_compose(&path) }).await;
        cx.update(|cx| on_change(FormChange::Compose(name, read), cx));
    })
    .detach();
}

/// A page asked for the chooser of "Install from local files" (Status): the
/// Gateway page opens it, once.
static CHOOSE_FILE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn ask_for_file() {
    CHOOSE_FILE.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn take_ask_for_file() -> bool {
    CHOOSE_FILE.swap(false, std::sync::atomic::Ordering::SeqCst)
}

/// "Install from local files": choose a gateway file on this computer, read
/// what it is, and say at once when it is not for `to`. Nothing is looked
/// up on the internet.
pub(crate) fn choose_file(to: sentient_installer_core::gateway_file::Target, done: std::rc::Rc<dyn Fn(Result<sentient_installer_core::gateway_file::LocalFile, String>, &mut App)>, cx: &mut App) {
    // Screens: the file named, without the desktop's chooser.
    let canned = std::env::var_os("SPM_DEBUG_GATEWAY_FILE").filter(|_| cfg!(debug_assertions)).map(std::path::PathBuf::from);
    let start = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| std::path::PathBuf::from(h).join("Downloads")).filter(|d| d.is_dir());
    let rx = canned.is_none().then(|| {
        crate::chooser::open(
            cx,
            crate::chooser::Ask { title: t!("Choose the gateway's file"), start: start.as_deref(), directory: false },
            PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(t!("Use this file").into()) },
        )
    });
    cx.spawn(async move |cx| {
        let path = match rx {
            None => canned,
            Some(rx) => match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            },
        };
        let Some(path) = path else { return };
        let read = cx
            .background_executor()
            .spawn(async move {
                let f = sentient_installer_core::gateway_file::read(&path)?;
                match f.unfit(&to) {
                    Some(why) => Err(why),
                    None => Ok(f),
                }
            })
            .await;
        cx.update(|cx| done(read, cx));
    })
    .detach();
}

/// What a computer that takes a gateway file is, from what is known of it.
pub(crate) fn file_target(windows: bool, machine: &str, can: &CanRun) -> sentient_installer_core::gateway_file::Target {
    sentient_installer_core::gateway_file::Target { windows, machine: machine.to_string(), native: can.native.clone(), docker: can.docker }
}

/// "Other version" of one gateway, here or on a server: every release its
/// way of running can take (not the one installed), and "Update from a
/// file". Picking opens the version dialog; `go` starts the update.
/// `all`: None while the releases are read; `failed`: why they were not.
#[allow(clippy::too_many_arguments)]
pub(crate) fn other_version(
    key: &str,
    name: String,
    s: Status,
    all: Option<Vec<Offer>>,
    failed: Option<String>,
    need: Option<Need>,
    target: sentient_installer_core::gateway_file::Target,
    can: CanRun,
    busy: bool,
    go: std::rc::Rc<dyn Fn(Offer, &mut App)>,
    again: std::rc::Rc<dyn Fn(&mut App)>,
) -> AnyElement {
    use crate::manager::update::{VersionList, version_menu};
    let windows = target.windows;
    let way = if windows { None } else if s.kind() == "docker" { Some(RunsAs::Docker) } else { Some(RunsAs::Native) };
    let installed = s.version.clone().unwrap_or_default();
    let offers: Vec<Offer> = all.as_deref().map(|a| installable(a, windows, way, &can)).unwrap_or_default().into_iter().filter(|o| o.version != installed).collect();
    // One it cannot be updated from here at all (a compose file's, one put
    // there by hand): the button says why.
    let any = offers.first().cloned().unwrap_or_else(|| Offer { packages: Vec::new(), ..Offer::of_tag(installed.clone()) });
    if let Some(why) = gateway::offer_blocker(&s, &any, windows).filter(|_| !offers.is_empty()) {
        return div().id(SharedString::from(format!("{key}-why"))).child(crate::ui::button(SharedString::from(key.to_string())).outline().label(t!("Other version")).disabled(true)).tooltip(crate::ui::tooltip(why)).into_any_element();
    }
    let list = match (&all, failed) {
        (_, Some(e)) if offers.is_empty() => VersionList::Failed(e),
        (None, _) => VersionList::Loading,
        _ => VersionList::Got(offers.iter().map(|o| (o.version.clone(), version_label(o, need.as_ref()), false)).collect()),
    };
    let ask = {
        let (s, name, go) = (s.clone(), name.clone(), go.clone());
        std::rc::Rc::new(move |o: Offer, cx: &mut App| crate::manager::update::open_version_dialog(ask_version(&name, &s, o, windows, go.clone()), cx))
    };
    let (by_file, by_list) = (ask.clone(), ask);
    version_menu(
        SharedString::from(key.to_string()),
        SharedString::from(key.to_string()),
        list,
        busy,
        std::rc::Rc::new(move |v, _, cx| {
            if let Some(o) = offers.iter().find(|o| o.version == v).cloned() {
                by_list(o, cx);
            }
        }),
        Some(std::rc::Rc::new(move |_, cx| {
            let (s, by_file) = (s.clone(), by_file.clone());
            choose_file(
                target.clone(),
                std::rc::Rc::new(move |r, cx| match r.and_then(|f| {
                    let o = Offer::of_file(f);
                    match gateway::offer_blocker(&s, &o, windows) {
                        Some(why) => Err(why),
                        None => Ok(o),
                    }
                }) {
                    Ok(o) => by_file(o, cx),
                    Err(e) => ui::show_error(t!("The file cannot be used"), e, cx),
                }),
                cx,
            )
        })),
        again,
    )
}

/// The version dialog of a gateway.
fn ask_version(name: &str, s: &Status, o: Offer, windows: bool, go: std::rc::Rc<dyn Fn(Offer, &mut App)>) -> crate::manager::update::VersionAsk {
    let installed = s.version.clone().unwrap_or_default();
    let order = sentient_installer_core::releases::compare(&o.version, &installed);
    let about = if order.is_lt() {
        t!("{version} is older than {installed}. The configuration and the data stay; a setting only {installed} knows is left out while {version} runs. If {version} does not start, the gateway's log says why, and this menu brings {installed} back.", version = o.version, installed = installed)
    } else {
        match s.kind() {
            "docker" => t!("{installed} to {version}. The container starts again with its volumes and settings.", installed = installed, version = o.version),
            _ => t!("{installed} to {version}. The configuration and the web page's password are kept.", installed = installed, version = o.version),
        }
    };
    let lost = gateway::connectors_lost(&installed, &o.version);
    let about = if lost.is_empty() {
        about
    } else {
        format!("{about} {}", t!("{version} does not run connectors of the type {types}: they are switched off, and run again after an update as soon as SENTIENT sends their configuration.", version = o.version, types = lost.join(", ")))
    };
    let about = match &o.local {
        Some(f) if f.checked => format!("{about} {}", t!("Checked against the checksum file beside it.")),
        Some(_) => format!("{about} {}", t!("No checksum file lies beside it, so the file could not be checked.")),
        None => about,
    };
    crate::manager::update::VersionAsk {
        product: ui::Product::Gateway,
        name: name.to_string().into(),
        from: installed.clone(),
        to: o.local.as_ref().map_or_else(|| o.version.clone(), |f| format!("{} · {}", o.version, f.file_name())),
        about,
        pill: None,
        why: gateway::offer_blocker(s, &o, windows),
        breaking: false,
        ok: if order.is_lt() { t!("Go back to {version}", version = o.version) } else if order.is_eq() { t!("Install {version} again", version = o.version) } else { t!("Update to {version}", version = o.version) }.into(),
        go: std::rc::Rc::new(move |_, _, cx| go(o.clone(), cx)),
    }
}

/// The button, outlined, left of Install: on Status and in the form's foot.
pub(crate) fn local_files_button(id: &'static str, busy: bool, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    crate::ui::probed(crate::ui::button(id).outline().label(t!("Install from local files")).disabled(busy).on_click(on_click)).into_any_element()
}

/// Steps that fetch, as steps that read a file at hand.
pub(crate) fn steps_from_file(steps: Vec<sentient_installer_core::progress::PlanStep>) -> Vec<sentient_installer_core::progress::PlanStep> {
    steps
        .into_iter()
        .map(|s| {
            if s.name.starts_with("Downloading") || s.name.starts_with("Pulling") {
                sentient_installer_core::progress::PlanStep::new("Reading the file").when(&["Reading Sentient Gateway", "Loading "]).weight(s.weight)
            } else {
                s
            }
        })
        .collect()
}

/// A compose file is a few KB: anything bigger is another file.
fn read_compose(path: &std::path::Path) -> Result<Option<Connection>, String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(1 << 20).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    Ok(sentient_installer_core::gateway_compose::read(&String::from_utf8_lossy(&bytes)))
}

/// What is said about a compose file read into the form.
fn import_note(name: &str, read: &Result<Option<Connection>, String>) -> (Tone, SharedString) {
    let c = match read {
        Err(e) => return (Tone::Bad, t!("{file} could not be read: {error}", file = name, error = e).into()),
        Ok(None) => return (Tone::Bad, t!("{file} has no gateway connection in it. Choose the docker-compose.yml SENTIENT made for the gateway.", file = name).into()),
        Ok(Some(c)) => c,
    };
    let mut words = vec![t!("Filled in from {file}.", file = name)];
    if c.host.is_none() {
        words.push(t!("The file does not give SENTIENT's address: check SENTIENT host.").to_string());
    }
    if c.token.is_none() {
        words.push(t!("The file has no access token to use: enter it below.").to_string());
    }
    (if words.len() == 1 { Tone::Good } else { Tone::Warn }, words.join(" ").into())
}

/// The versions an install can use the way chosen: those with the package
/// for this Linux, the image, or the Windows installer.
pub(crate) fn installable(all: &[Offer], windows: bool, way: Option<RunsAs>, can: &CanRun) -> Vec<Offer> {
    all.iter()
        .filter(|o| match (way, &can.native) {
            _ if windows => o.installer.is_some(),
            // Known by its tag alone (no page): its packages are not known.
            (Some(RunsAs::Native), Some(Ok(p))) => o.page.is_empty() || p.find(&o.packages, &o.version).is_some(),
            _ => !o.image_missing,
        })
        .cloned()
        .collect()
}

/// `4.19.1 · 2026-12-23`, or that SENTIENT needs a newer one.
fn version_label(o: &Offer, need: Option<&Need>) -> String {
    match need.filter(|n| n.is_older(&o.version)) {
        Some(n) => t!("{version} · older than SENTIENT {sentient} needs", version = o.version, sentient = n.sentient),
        None if o.date.is_empty() => o.version.clone(),
        None => format!("{} · {}", o.version, o.date),
    }
}

/// What the SENTIENT a gateway sends to needs, when that is the one beside
/// it (`host` is the same computer) of a known version (`sentient`).
pub(crate) fn needed(all: &sentient_installer_core::compatibility::Compatibility, sentient: &str, host: &str) -> Option<Need> {
    sentient_installer_core::distro::gateway_docker::is_loopback(host).then(|| all.need(sentient)).flatten()
}

fn need_text(n: &Need) -> String {
    t!("SENTIENT {sentient} needs gateway {version} or later. An older one connects, but some of SENTIENT's gateway features do not work with it.", sentient = n.sentient, version = n.gateway)
}

/// The note under a gateway (to install, or installed) older than SENTIENT
/// needs.
pub(crate) fn older_note(theme: &gpui_kit::component::Theme, need: Option<&Need>, gateway: &str) -> Option<Div> {
    need.filter(|n| n.is_older(gateway)).map(|n| ui::outcome(theme, Tone::Warn, need_text(n)))
}

/// What an install could use on a computer without a gateway.
#[derive(Debug, Clone, Default)]
pub(crate) struct CanRun {
    /// Docker is there (None: not known, an older agent).
    pub docker: Option<bool>,
    /// The gateway's package for it, or why there is none (None: not known).
    pub native: Option<Result<Package, NoPackage>>,
}

impl CanRun {
    /// From the list of gateways there.
    pub fn of_list(l: &List) -> Self {
        CanRun { docker: Some(l.docker), native: gateway_package::of_word(&l.native) }
    }

    /// From a server's `gateway-status` line; `detected`: os-release's ID
    /// and the processor its first connection found, for an agent too old
    /// to say `native=`.
    pub fn of_line(get: &dyn Fn(&str) -> String, detected: Option<(&str, &str)>) -> Self {
        let docker = match get("docker").as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        };
        let native = gateway_package::of_word(&get("native")).or_else(|| detected.and_then(|(id, arch)| gateway_package::of_distro(id, arch)));
        CanRun { docker, native }
    }
}

/// What "Runs as" offers for an install: only what the computer can run.
#[derive(Debug, Clone)]
pub(crate) struct InstallRunsAs {
    /// The ways offered on Linux, the default first (none: Windows).
    pub ways: Vec<RunsAs>,
    /// The one way, in words.
    pub value: String,
    /// The (i): what each way is, and why one is not offered.
    pub help: String,
    /// Native is taken by another gateway there: why it is off.
    pub native_off: Option<String>,
}

/// What "Runs as" offers on `place`. `native_is`: the gateway that is
/// native there already (its package installs one service). Err: nothing it can run (its reason,
/// for the disabled Install).
pub(crate) fn install_runs_as(windows: bool, can: &CanRun, native_is: Option<&str>, place: &str) -> Result<InstallRunsAs, String> {
    if windows {
        return Ok(InstallRunsAs {
            ways: Vec::new(),
            value: t!("Windows service SentientGateway").into(),
            help: t!("Only what {place} can run\n\nOn Windows the gateway runs as the service SentientGateway, from its installer.", place = place),
            native_off: None,
        });
    }
    let no_native = matches!(can.native, Some(Err(_))).then(|| t!("A native service is not offered: it needs systemd and a package for this Linux and processor.").to_string());
    let native_off = native_is.map(|n| t!("{name} is the native gateway, and there can be one. A further gateway runs in Docker.", name = n));
    let native = matches!(can.native, Some(Ok(_))) && native_off.is_none();
    let docker = can.docker != Some(false);
    let mut ways = Vec::new();
    let mut help = Vec::new();
    if native {
        ways.push(RunsAs::Native);
        help.push(t!("Native service: the gateway's own package, run by systemd. Configuration in /etc/sentient-gateway, data and logs in /var/lib/sentient-gateway.").to_string());
    }
    if docker {
        ways.push(RunsAs::Docker);
        help.push(t!("Docker container: {name}, with its configuration, data and logs in volumes of their own.", name = gateway::CONTAINER));
    }
    if ways.is_empty() {
        let docker = t!("Docker is not on {place}. Install Docker Engine there and refresh: the Platform Manager runs the gateway on Linux as a Docker container.", place = place);
        return Err(native_off.or(no_native).into_iter().chain([docker]).collect::<Vec<_>>().join("\n\n"));
    }
    help.extend(no_native.filter(|_| native_off.is_none()));
    if !docker {
        help.push(t!("A Docker container is not offered: Docker is not on {place}.", place = place));
    }
    let value = if native { t!("Service {name}", name = "sentient-gateway.service") } else { t!("Docker container {name}", name = gateway::CONTAINER) };
    Ok(InstallRunsAs { ways, value, help: help.join("\n\n"), native_off })
}

/// Why Install cannot run (its reason), or None: nothing `place` can run
/// (`runs`), and for the way chosen: an image not published yet, a release
/// without the package for `place`, or without its Windows installer.
pub(crate) fn install_blocker(windows: bool, runs: &Result<InstallRunsAs, String>, way: Option<RunsAs>, can: &CanRun, offer: Option<&Offer>, place: &str) -> Option<String> {
    if let Err(why) = runs {
        return Some(why.clone());
    }
    let o = offer?;
    // A file at hand was read and found to fit.
    if o.local.is_some() {
        return None;
    }
    if windows {
        return o.installer.is_none().then(|| t!("Gateway {version} has no Windows installer.", version = o.version));
    }
    match (way, &can.native) {
        // No packages listed at all: the newest version came from Docker
        // Hub (GitHub's list could not be had); the install reads the release.
        (Some(RunsAs::Native), Some(Ok(p))) => (!o.packages.is_empty() && p.find(&o.packages, &o.version).is_none()).then(|| t!("Gateway {version} has no package for {place}.", version = o.version, place = place)),
        _ => o.image_missing.then(|| sentient_installer_core::dockerhub::not_published(&o.version)),
    }
}

/// What Install installs, beside its button.
pub(crate) fn install_about(windows: bool, way: Option<RunsAs>, version: &str) -> String {
    if windows {
        t!("Sentient Gateway {version}, the installer from the SENTIENT releases site, checked before use", version = version)
    } else if way == Some(RunsAs::Native) {
        t!("Sentient Gateway {version}, its package from the SENTIENT releases site, checked before use", version = version)
    } else {
        t!("Sentient Gateway {version}, the quakestring/sentient-gateway-rs image, run by Docker", version = version)
    }
}

/// Install on this computer. A package is the administrator's to install:
/// the root job takes the token on its standard input, never on a command
/// line, and records the gateway as managed here.
fn install_here(sink: &sentient_installer_core::progress::ProgressFn, offer: &Offer, settings: &Settings, way: RunsAs) -> Result<(), String> {
    if way == RunsAs::Docker || cfg!(windows) {
        return gateway::install(sink, offer, settings, way);
    }
    let secrets = crate::remote::GatewaySecrets { token: settings.token.clone(), name: settings.name.clone(), page_port: settings.page_port, ..Default::default() };
    let line = serde_json::to_string(&secrets).map_err(|e| e.to_string())?;
    let mut args = crate::remote::gateway_install_args(&settings.host, settings.port, &offer.version, crate::remote::GatewayInstall::Native);
    args.retain(|a| a != "--staged");
    args.push("--secrets-stdin".into());
    let args = crate::remote::from_gateway_file(args, offer.local.as_ref().map(|f| f.path.as_path()));
    crate::rootjob::run_with_input(&args, Some(format!("{line}\n").as_str()), sink).map(|_| ())
}

/// Update the gateway on this computer: a native one's package as
/// administrator (crate::rootjob), any other in this process.
pub(crate) fn update_here(sink: &sentient_installer_core::progress::ProgressFn, offer: &Offer, id: Option<&str>) -> Result<(), String> {
    if needs_root(id) {
        let job = match &offer.local {
            Some(f) => vec!["gateway-update".to_string(), "--file".into(), f.path.display().to_string()],
            None => vec!["gateway-update".to_string(), offer.version.clone()],
        };
        return crate::rootjob::run(&gateways::one(id, job), sink).map(|_| ());
    }
    gateway::update_one(sink, offer, id)
}

/// A native gateway's package and service are the administrator's.
fn needs_root(id: Option<&str>) -> bool {
    cfg!(target_os = "linux") && !crate::rootjob::is_root() && gateway::packaged_service(&many::on(id, gateway::status))
}

/// Update several, one after the other (crate::gateways::update_each); one
/// that fails does not keep the next from its update.
pub(crate) fn update_all_here(sink: &sentient_installer_core::progress::ProgressFn, offer: &Offer, ids: &[String]) -> Result<(), String> {
    let (root, own): (Vec<String>, Vec<String>) = ids.iter().cloned().partition(|id| needs_root(Some(id)));
    let mut failed = Vec::new();
    for id in &root {
        if let Err(e) = update_here(sink, offer, Some(id)) {
            failed.push(format!("{id}: {e}"));
        }
    }
    if !own.is_empty() {
        if let Err(e) = gateways::update_each(sink, offer, &own) {
            failed.push(e);
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("\n"));
    }
    sink(sentient_installer_core::progress::Progress::Done { message: t!("{version} installed. Up to date.", version = offer.version) });
    Ok(())
}

/// Start, stop or restart one gateway.
pub(crate) fn control_here(sink: &sentient_installer_core::progress::ProgressFn, id: Option<&str>, action: &str) -> Result<(), String> {
    many::on(id, || gateway::control(sink, action))
}

/// The name of the gateway that is native here.
pub(crate) fn native_name(l: Option<&List>) -> Option<String> {
    l.and_then(|l| l.native()).map(|i| i.name.clone())
}

/// Repair and uninstall's Gateway choice: the gateway found, and its removal.
pub(crate) fn remove_panel(theme: &gpui_kit::component::Theme, id: impl std::fmt::Display, name: String, runs_as: String, button: AnyElement) -> Div {
    ui::panel(theme)
        .child(ui::product_head(ui::Product::Gateway, name, None))
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(div().min_w_0().flex_shrink(1.).text_sm().text_color(theme.muted_foreground).child(runs_as))
                .child(ui::info(SharedString::from(format!("{id}-help")), t!("The gateway is stopped and removed. Its configuration and data are kept unless you choose otherwise. SENTIENT is not touched.").into())),
        )
        .children(ui::card_buttons(theme, vec![button]))
}

/// Why "Sends to" is not shown for a native gateway an unprivileged
/// Platform Manager cannot read.
fn unreadable_help() -> &'static str {
    t!("The gateway keeps its settings in /etc/sentient-gateway, open to its own account only (the access token is in them). The Platform Manager does not loosen that: Read its settings reads them as administrator, once with your password, and keeps only the platform host, the port and the web page's address, never the token or a password.")
}

/// The one line for an older Python gateway's container (Status::legacy).
pub(crate) fn legacy_line(name: &str, place: &str) -> String {
    t!("The older Sentient Gateway (the Python one) is on {place}, in the container {name}. The Platform Manager leaves it as it is.", place = place, name = name)
}

/// The (i) beside "Update to <v>" for the older Python gateway: what the
/// update does and what does not carry over
/// (sentient_installer_core::distro::gateway_legacy).
pub(crate) fn legacy_update_help() -> String {
    let mut t = t!("Updates the older Python gateway to the Sentient Gateway in Docker. Its configuration is backed up first; the connection, the connectors and the gateway's identity (token, client id) carry over, so SENTIENT sees the same gateway. The older gateway is removed only once the new one is connected; if anything fails, it runs again as before.\n\nWhat does not carry over:").to_string();
    for n in sentient_installer_core::distro::gateway_legacy::NOT_CARRIED {
        t.push_str("\n• ");
        t.push_str(n);
    }
    t
}

/// The older gateway's version: its image's tag when it is one.
fn legacy_version(image: Option<&str>) -> String {
    image
        .and_then(|i| i.split('@').next())
        .and_then(|i| i.rsplit_once(':'))
        .map(|(_, t)| t)
        .filter(|t| !t.contains('/') && t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|t| t!("{version} (the older Python gateway)", version = t))
        .unwrap_or_else(|| t!("the older Python gateway").into())
}

/// The older Python gateway alone, here or on a server: what it is and
/// "Update to <v>" (the normal update job: gateway::update carries it to
/// the Rust gateway). `offer`: the newest release (None: still looking or
/// none); `why`: why it cannot run there (the button is then off with it).
#[allow(clippy::too_many_arguments)]
pub(crate) fn legacy_panel(
    theme: &gpui_kit::component::Theme,
    id: &'static str,
    name: &str,
    image: Option<&str>,
    offer: Option<&Offer>,
    looking: Option<String>,
    why: Option<String>,
    busy: bool,
    on_update: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
) -> Div {
    // The update at the card's foot, at the right (the actions rule).
    let update: Vec<AnyElement> = match offer {
        Some(o) => {
            let button = crate::ui::button(SharedString::from(format!("{id}-update")))
                .primary()
                .label(t!("Update to {version}", version = o.version))
                .disabled(busy || why.is_some())
                .on_click(move |_, w, cx| on_update(w, cx));
            let button = match why {
                Some(w) => div().id(SharedString::from(format!("{id}-update-why"))).child(button).tooltip(crate::ui::tooltip(w)).into_any_element(),
                None => button.into_any_element(),
            };
            ui::card_actions(
                theme,
                h_flex()
                    .gap(crate::ui::button_gap())
                    .flex_wrap()
                    .justify_end()
                    .items_center()
                    .child(crate::ui::probed(button)),
            )
            .into_iter()
            .map(IntoElement::into_any_element)
            .collect()
        }
        None => vec![div().text_sm().text_color(theme.muted_foreground).child(looking.unwrap_or_else(|| t!("Looking for gateway updates…").into())).into_any_element()],
    };
    ui::panel(theme)
        .child(
            h_flex()
                .gap_3()
                .flex_wrap()
                .items_center()
                .child(ui::product_logo(ui::Product::Gateway, 28.))
                .child(div().font_weight(FontWeight::MEDIUM).child("Sentient Gateway"))
                .when(offer.is_some(), |r| r.child(ui::pill(theme, Tone::Warn, t!("Update available")))),
        )
        .child(ui::fact(theme, t!("Version"), legacy_version(image)))
        .child(ui::fact(theme, t!("Runs as"), t!("Docker container {name}", name = name)))
        .children(offer.map(|o| ui::fact_help(theme, t!("Update available"), offer_line(o), legacy_update_help())))
        .children(update)
}

/// "4.24.0 · 2026-11-17": the offered release on a gateway's card.
fn offer_line(o: &Offer) -> String {
    if o.date.is_empty() { o.version.clone() } else { format!("{} · {}", o.version, o.date) }
}

/// The gateway's line on the Update pages and in Setup's choices: what
/// its update would be.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GatewayUpdate {
    pub version: String,
    /// One sentence: from what to what, and what it keeps.
    pub about: String,
    /// Why it cannot run here (the line is then greyed with it).
    pub why: Option<String>,
    /// The older Python gateway (its (i) says what does not carry over).
    pub older: bool,
}

/// The update `offer` gives the gateway found as `s` (None: no gateway, or
/// nothing newer). `windows`: the computer it runs on.
pub(crate) fn gateway_update(s: &Status, offer: Option<&Offer>, windows: bool) -> Option<GatewayUpdate> {
    let o = offer?;
    let why = gateway::offer_blocker(s, o, windows);
    if !s.installed {
        let name = s.legacy.clone()?;
        return Some(GatewayUpdate {
            version: o.version.clone(),
            about: t!(
                "The older Python gateway (the container {name}) to Sentient Gateway {version}. Its configuration is backed up and carried over with the same identity; if anything fails, it runs again as before.",
                name = name,
                version = o.version
            ),
            why,
            older: true,
        });
    }
    let installed = s.version.clone()?;
    if !sentient_installer_core::releases::is_newer(&o.version, &installed, false) {
        return None;
    }
    let about = match s.kind() {
        "docker" => t!("{installed} to {version}. The container starts again with its volumes and settings.", installed = installed, version = o.version),
        "windows-service" | "service" => t!("{installed} to {version}. The configuration and the web page's password are kept.", installed = installed, version = o.version),
        _ => t!("{installed} to {version}.", installed = installed, version = o.version),
    };
    Some(GatewayUpdate { version: o.version.clone(), about, why, older: false })
}

/// The line's "Update to <v>": off with its reason as a tooltip, and for
/// the older gateway an (i) with what does not carry over.
pub(crate) fn update_button(_theme: &gpui_kit::component::Theme, id: impl Into<SharedString>, u: &GatewayUpdate, busy: bool, on_click: std::rc::Rc<dyn Fn(&mut Window, &mut App)>) -> Div {
    let id: SharedString = id.into();
    let button = crate::ui::button(id.clone()).primary().label(t!("Update to {version}", version = u.version)).disabled(busy || u.why.is_some()).on_click(move |_, w, cx| on_click(w, cx));
    let button = match &u.why {
        Some(w) => div().id(SharedString::from(format!("{id}-why"))).child(button).tooltip(crate::ui::tooltip(w.clone())).into_any_element(),
        None => button.into_any_element(),
    };
    h_flex()
        .gap_1()
        .items_center()
        .child(crate::ui::probed(button))
        .when(u.older, |r| r.child(ui::info(SharedString::from(format!("{id}-help")), legacy_update_help().into())))
}

/// The steps a gateway update shows (the engine's own step names): the
/// older Python gateway's update, a service's installer or package
/// (`kind`: gateway::Status::kind), or a container started again on the
/// new image.
pub(crate) fn update_plan(older: bool, kind: &str, version: &str) -> Vec<sentient_installer_core::progress::PlanStep> {
    use sentient_installer_core::progress::PlanStep;
    let start = format!("Starting Sentient Gateway {version}");
    if older {
        vec![
            PlanStep::new("Pulling the new gateway").when(&["Pulling "]).weight(3.),
            PlanStep::new("Backing up the configuration").when(&["Backing up the gateway's configuration"]),
            PlanStep::new("Stopping the older gateway").when(&["Stopping the older gateway"]),
            PlanStep::new(start),
            PlanStep::new("Waiting for the new gateway to connect to SENTIENT").weight(2.),
            PlanStep::new("Removing the older gateway's container").when(&["Removing the older gateway's container"]),
        ]
    } else if kind == "service" {
        package_steps(version)
    } else if kind == "windows-service" {
        vec![
            PlanStep::new("Downloading the installer").when(&["Downloading Sentient Gateway"]).weight(3.),
            PlanStep::new(format!("Installing Sentient Gateway {version}")).weight(2.),
        ]
    } else {
        vec![PlanStep::new("Pulling the new gateway").when(&["Pulling "]).weight(3.), PlanStep::new(start)]
    }
}

/// The steps of the gateway's package going on (the engine's own names,
/// sentient_installer_core::distro::gateway_native).
pub(crate) fn package_steps(version: &str) -> Vec<sentient_installer_core::progress::PlanStep> {
    use sentient_installer_core::progress::PlanStep;
    vec![
        PlanStep::new(format!("Downloading Sentient Gateway {version}")).when(&["Downloading Sentient Gateway"]).weight(3.),
        PlanStep::new(format!("Installing Sentient Gateway {version}")).weight(2.),
    ]
}

/// The gateway's line on the Update page when there is no update: what is
/// installed, and a label. None: no gateway here at all.
pub(crate) fn gateway_summary(s: &Status, checked: Option<bool>) -> Option<(String, Option<(Tone, &'static str)>)> {
    if !s.installed && s.legacy.is_none() {
        return None;
    }
    // One whole text for each state: what is installed, and what is known.
    enum What<'a> {
        Version(&'a str),
        Unknown,
        Older,
    }
    let what = match (s.installed, s.version.as_deref()) {
        (true, Some(v)) => What::Version(v),
        (true, None) => What::Unknown,
        (false, _) => What::Older,
    };
    Some(match (checked, what) {
        (None, What::Version(v)) => (t!("{version} installed. Checking…", version = v), None),
        (None, What::Unknown) => (t!("Installed, its version not known. Checking…").into(), None),
        (None, What::Older) => (t!("The older Python gateway. Checking…").into(), None),
        (Some(false), What::Version(v)) => (t!("{version} installed.", version = v), Some((Tone::Neutral, t!("Not checked")))),
        (Some(false), What::Unknown) => (t!("Installed, its version not known.").into(), Some((Tone::Neutral, t!("Not checked")))),
        (Some(false), What::Older) => (t!("The older Python gateway.").into(), Some((Tone::Neutral, t!("Not checked")))),
        (Some(true), What::Unknown) => (t!("Installed, its version not known: updates cannot be checked.").into(), None),
        (Some(true), What::Version(v)) => (t!("{version} installed. Up to date.", version = v), Some((Tone::Good, t!("Up to date")))),
        (Some(true), What::Older) => (t!("The older Python gateway. Up to date.").into(), Some((Tone::Good, t!("Up to date")))),
    })
}

/// The web page's "Off" explained for how the gateway runs.
pub(crate) fn page_off_help(kind: &str) -> &'static str {
    match kind {
        "docker" => t!("The gateway's own web page is off. In a container it is turned on with ST_GW_UI=on (the container is created again)."),
        "windows-service" => t!("The gateway's own web page is off in its settings (localUi in st_gateway.json, or ST_GW_UI in the service's environment). The gateway's installer turns it on again."),
        _ => t!("The gateway's own web page is off in its settings (localUi.enabled in /etc/sentient-gateway/st_gateway.json, or ST_GW_UI in the service's environment)."),
    }
}

/// The last administrator's read of a native gateway's settings: the
/// gateway it was (its service or program), when (for a re-read), and the
/// non-secret values (host, port, page).
struct AdminRead {
    of: String,
    at: std::time::Instant,
    host: Option<String>,
    port: Option<u16>,
    page_url: Option<String>,
    /// The settings card's values (gateway-settings-json; no secret in them).
    settings: Option<GwSettings>,
}

static ADMIN_READ: std::sync::Mutex<Option<AdminRead>> = std::sync::Mutex::new(None);
/// A root helper that is alive anyway re-reads at most this often.
const ADMIN_REREAD: Duration = Duration::from_secs(60);

fn native_key(s: &Status) -> String {
    s.service.clone().or_else(|| s.program.clone()).unwrap_or_default()
}

/// Run `gateway-status` as root (crate::rootjob: the job's own line, which
/// carries no secret: no token, no password) and keep its values for the
/// page. Asks for the password only inside a user action
/// (sentient_installer_core::elevation::may_prompt).
fn admin_read(id: Option<&str>) -> Result<Status, String> {
    // The jobs print their answer as a plain line, which only the sink gets
    // (crate::rootjob::run returns the jobs' log lines).
    let answer = |job: &str| -> Result<Vec<String>, String> {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let l2 = lines.clone();
        let sink: sentient_installer_core::progress::ProgressFn = std::sync::Arc::new(move |p| {
            if let sentient_installer_core::progress::Progress::Log { line } = p {
                if let Ok(mut v) = l2.lock() {
                    v.push(line);
                }
            }
        });
        crate::rootjob::run(&gateways::one(id, vec![job.to_string()]), &sink)?;
        let got = lines.lock().map(|v| v.clone()).unwrap_or_default();
        Ok(got)
    };
    let line = answer("gateway-status")?.into_iter().rev().find(|l| l.starts_with("installed=")).ok_or(t!("The administrator's read gave no gateway state."))?;
    let s = status_of_line(&line);
    // The card's values in the same helper (no second prompt).
    let settings = answer("gateway-settings-json").ok().and_then(|lines| crate::remote::settings_of_output(&lines.join("\n")).ok());
    if let Ok(mut g) = ADMIN_READ.lock() {
        *g = Some(AdminRead { of: native_key(&s), at: std::time::Instant::now(), host: s.host.clone(), port: s.port, page_url: s.page_url.clone(), settings });
    }
    Ok(s)
}

/// `s` with an administrator's read of the same gateway applied: its
/// settings are known again.
fn with_admin_read(mut s: Status) -> Status {
    if !s.config_unreadable {
        return s;
    }
    let due = ADMIN_READ.lock().ok().is_none_or(|g| g.as_ref().is_none_or(|r| r.of != native_key(&s) || r.at.elapsed() > ADMIN_REREAD));
    // Only while the root helper lives (no prompt from a page's poll).
    if due && sentient_installer_core::elevation::alive() {
        let _ = admin_read(Some(&s.id()));
    }
    if let Ok(g) = ADMIN_READ.lock() {
        if let Some(r) = g.as_ref().filter(|r| r.of == native_key(&s)) {
            s.host = r.host.clone();
            s.port = r.port;
            s.page_url = r.page_url.clone();
            s.config_unreadable = false;
        }
    }
    s
}

/// The gateway here, what an install could use when there is none, and the
/// record.
fn read_local() -> (List, CanRun, String, Option<GatewayRecord>) {
    let list = local_list();
    let can = if cfg!(windows) { CanRun::default() } else { CanRun::of_list(&list) };
    (list, can, local_sentient(), crate::gateway_record::load())
}

/// The version of the SENTIENT on this computer: its record's, or what runs
/// when that is a tag like `latest`.
fn local_sentient() -> String {
    // Screens: a SENTIENT of this version here.
    if let Some(v) = std::env::var("SPM_DEBUG_GATEWAY_SENTIENT").ok().filter(|_| cfg!(debug_assertions)) {
        return v;
    }
    let Some(r) = InstallationRecord::load() else { return String::new() };
    if r.sentient_version.starts_with(|c: char| c.is_ascii_digit()) { r.sentient_version } else { sentient_installer_core::distro::idle::reading(|| crate::installation::running_version(&r)).unwrap_or_default() }
}

/// Every gateway on this computer. Screens: SPM_DEBUG_GATEWAYS names a file
/// with a canned list (crate::gateways::List as JSON), SPM_DEBUG_GATEWAY one
/// canned gateway.
pub(crate) fn local_list() -> List {
    read_list(|| gateways::list(&more_now))
}

/// The same without their settings and what an install could use (Status,
/// Update).
pub(crate) fn local_brief() -> List {
    read_list(gateways::brief)
}

fn read_list(read: impl FnOnce() -> List) -> List {
    #[cfg(debug_assertions)]
    {
        if let Some(l) = std::env::var_os("SPM_DEBUG_GATEWAYS").and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()) {
            return l;
        }
        if let Ok(t) = std::env::var("SPM_DEBUG_GATEWAY") {
            let t = debug_fixture(&t).map(str::to_string).unwrap_or(t);
            let kv: std::collections::HashMap<&str, String> = t.split([' ', '+']).filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k, v.replace("%20", " ").replace("%25", "%"))).collect();
            return List::of_line(&|k| kv.get(k).cloned().unwrap_or_default());
        }
    }
    // A read: SENTIENT's stopped WSL distro stays stopped (Windows).
    let mut l = sentient_installer_core::distro::idle::reading(read);
    for i in &mut l.items {
        i.status = with_admin_read(i.status.clone());
    }
    l
}

/// The first gateway here, or none (pages that ask only whether there is
/// one, and which version).
pub(crate) fn local_status() -> Status {
    let l = local_brief();
    Status { legacy: l.legacy.clone(), legacy_image: l.legacy_image.clone(), ..l.items.into_iter().next().map(|i| i.status).unwrap_or_default() }
}

/// A gateway's settings in short, read again after MORE_REREAD or when it
/// was started or stopped: the list itself is read every few seconds.
fn more_now(s: &Status) -> many::More {
    static READ: std::sync::Mutex<Option<std::collections::HashMap<String, (std::time::Instant, bool, many::More)>>> = std::sync::Mutex::new(None);
    let id = s.id();
    if let Some((at, running, m)) = READ.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&id).cloned())) {
        if running == s.running && at.elapsed() < MORE_REREAD {
            return m;
        }
    }
    let m = local_settings(&with_admin_read(s.clone())).map(|g| many::More::of(&g)).unwrap_or_default();
    if let Ok(mut g) = READ.lock() {
        g.get_or_insert_with(Default::default).insert(id, (std::time::Instant::now(), s.running, m.clone()));
    }
    m
}

const MORE_REREAD: Duration = Duration::from_secs(15);

fn debug_open() -> Option<String> {
    std::env::var("SPM_DEBUG_GATEWAY_OPEN").ok().filter(|_| cfg!(debug_assertions))
}

/// The card's settings of the gateway on this computer: read here (Docker,
/// the Windows service, a readable native one), or from the last
/// administrator's read of a native one. Screens: SPM_DEBUG_GATEWAY_SETTINGS
/// names a fixture (crate::manager::gateway_settings::debug_settings).
pub(crate) fn local_settings(status: &Status) -> Result<GwSettings, String> {
    // Screens: the fixture named, else the one of the canned gateway's name;
    // a canned gateway is never read for real.
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("SPM_DEBUG_GATEWAY_SETTINGS").ok().or_else(|| std::env::var("SPM_DEBUG_GATEWAY").ok()) {
        return crate::manager::gateway_settings::debug_settings(&n).ok_or_else(|| format!("no settings fixture {n}"));
    }
    if status.kind() == "service" && cfg!(target_os = "linux") && !crate::rootjob::is_root() {
        if let Some(s) = ADMIN_READ.lock().ok().and_then(|g| g.as_ref().filter(|r| r.of == native_key(status)).and_then(|r| r.settings.clone())) {
            return Ok(s);
        }
        if status.config_unreadable {
            return Err(t!("readable by an administrator only. Read its settings (above) reads them, once with your password.").into());
        }
    }
    Ok(many::on(Some(&status.id()), || gs::read(status)))
}

/// Test connection on this computer (as root for a native gateway).
fn test_here(status: &Status, as_root: bool) -> Result<String, String> {
    if !as_root {
        return many::on(Some(&status.id()), || gs::test_connection(status));
    }
    let done = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let d2 = done.clone();
    let sink: sentient_installer_core::progress::ProgressFn = std::sync::Arc::new(move |p| {
        if let sentient_installer_core::progress::Progress::Done { message } = p {
            if let Ok(mut g) = d2.lock() {
                *g = Some(message);
            }
        }
    });
    crate::rootjob::run(&gateways::one(Some(&status.id()), vec!["gateway-test".to_string()]), &sink)?;
    let m = done.lock().ok().and_then(|g| g.clone());
    m.ok_or_else(|| t!("The test gave no answer.").to_string())
}

/// Screens: canned gateways by name, one per way it runs (fictional names).
#[cfg(debug_assertions)]
pub(crate) fn debug_fixture(name: &str) -> Option<&'static str> {
    Some(match name {
        "docker" => "installed=true version=4.16.1 running=true host=127.0.0.1 port=1883 page=off container=sentient-gateway managed=true kind=docker image=quakestring/sentient-gateway-rs:4.16.1 volumes=st-gw-config,st-gw-data,st-gw-logs",
        "docker-via" | "docker-via-off" => "installed=true version=4.18.2 running=true host=127.0.0.1 port=1883 page=off container=sentient-gateway managed=true kind=docker image=quakestring/sentient-gateway-rs:4.18.2 volumes=st-gw-config,st-gw-data",
        "compose" => "installed=true version=4.16.1 running=true host=10.0.0.5 port=1883 page=off container=plant-gw managed=false kind=docker image=quakestring/sentient-gateway-rs:4.16.1 compose=/srv/example-site/gateway project=gateway volumes=gw-config,gw-data",
        "legacy" => "installed=false legacy=example-old-gw legacy_image=quakestring/sentient-gateway:3.7.10",
        "legacy-running" => "installed=false legacy=example-old-gw legacy_image=quakestring/sentient-gateway:latest",
        "docker-legacy" => "installed=true version=4.16.1 running=true host=127.0.0.1 port=1883 page=off container=sentient-gateway managed=true kind=docker image=quakestring/sentient-gateway-rs:4.16.1 volumes=st-gw-config,st-gw-data,st-gw-logs legacy=example-old-gw",
        "native" => "installed=true version=4.16.1 running=true host=127.0.0.1 port=1883 page=http://127.0.0.1:8642/ kind=service service=sentient-gateway.service program=/usr/bin/sentient-gateway package=sentient-gateway",
        "native-unreadable" => "installed=true version=4.16.1 running=true page=off kind=service service=sentient-gateway.service program=/usr/bin/sentient-gateway package=sentient-gateway unreadable=true",
        "native-hand" => "installed=true version=4.16.1 running=false host=192.168.10.20 port=1883 page=off kind=service service=example-gw.service program=/usr/local/lib/sentient-gateway/sentient-gateway",
        "windows" => "installed=true version=4.16.1 running=true host=127.0.0.1 port=1883 page=http://127.0.0.1:8642/ managed=true kind=windows-service",
        // None installed: the install form, with both ways to run it, with
        // only one, and with none.
        "none" => "installed=false docker=true native=deb/amd64",
        "none-nodocker" => "installed=false docker=false native=deb/amd64",
        "none-nonative" => "installed=false docker=true native=no/systemd",
        "none-neither" => "installed=false docker=false native=no/distro",
        _ => return None,
    })
}

/// A Status from a `gateway-status` line (headless: `key=value` with
/// spaces as %20).
pub(crate) fn status_of_line(line: &str) -> Status {
    let kv: std::collections::HashMap<String, String> =
        line.split([' ', '+']).filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.replace("%20", " ").replace("%25", "%"))).collect();
    status_of(&|k| kv.get(k).cloned().unwrap_or_default())
}

pub(crate) use crate::gateways::status_of;

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the standard one.
    use super::{cleared_values, clears_form, import_note, needed, version_label, install_blocker, install_runs_as, installable, job_clears_form, Connection, Tone, CanRun, RunsAs, JobState, ADMIN_READ, AdminRead, Offer, Status, gateway_summary, gateway_update, update_plan, legacy_update_help, legacy_version, page_off_help, status_of_line, with_admin_read};

    /// A removal of one of several says so, and keeps a shared image.
    #[test]
    fn removing_one_of_several() {
        use crate::gateways::List;
        let item = |n: &str, image: &str| crate::gateways::Item { name: n.to_uppercase(), status: Status { installed: true, container: Some(n.into()), managed: true, image: Some(image.into()), ..Status::default() }, ..Default::default() };
        let l = List { items: vec![item("a", "gw:1"), item("b", "gw:1"), item("c", "gw:2")], ..List::default() };
        let of = |n: usize| super::RemoveTarget::of(&l.items[n].status, None).beside(Some(&l));
        assert_eq!((of(0).others, of(0).title.as_deref(), of(0).image_shared), (2, Some("A"), true));
        assert!(!of(2).image_shared);
        let alone = List { items: vec![item("a", "gw:1")], ..List::default() };
        let t = super::RemoveTarget::of(&l.items[0].status, None).beside(Some(&alone));
        assert_eq!((t.others, t.title, t.image_shared), (0, None, false));
    }

    #[test]
    fn a_status_line_round_trips() {
        let s = status_of_line("installed=true version=4.16.1 running=true page=off kind=service service=sentient-gateway.service program=/usr/bin/sentient-gateway package=sentient-gateway unreadable=true");
        assert_eq!((s.kind(), s.config_unreadable, s.page_url.clone(), s.host.clone()), ("service", true, None, None));
        let d = status_of_line("installed=true kind=docker container=sentient-gateway managed=true image=quakestring/sentient-gateway-rs:4.16.1 legacy=example-old-gw compose=/srv/example%20site");
        assert!(d.managed);
        assert_eq!(d.legacy.as_deref(), Some("example-old-gw"));
        assert_eq!(d.compose_dir.as_deref(), Some("/srv/example site"));
    }

    #[test]
    fn the_page_off_hint_fits_how_it_runs() {
        assert!(page_off_help("docker").contains("ST_GW_UI=on"));
        assert!(!page_off_help("service").contains("container"));
        assert!(page_off_help("service").contains("/etc/sentient-gateway"));
    }

    #[test]
    fn an_admin_read_fills_only_its_own_gateway() {
        let unreadable = Status { installed: true, service: Some("sentient-gateway.service".into()), config_unreadable: true, ..Status::default() };
        *ADMIN_READ.lock().unwrap() = Some(AdminRead { of: "other.service".into(), at: std::time::Instant::now(), host: Some("10.0.0.9".into()), port: Some(1883), page_url: None, settings: None });
        assert!(with_admin_read(unreadable.clone()).host.is_none());
        *ADMIN_READ.lock().unwrap() = Some(AdminRead { of: "sentient-gateway.service".into(), at: std::time::Instant::now(), host: Some("10.0.0.9".into()), port: Some(1883), page_url: Some("http://127.0.0.1:8642/".into()), settings: None });
        let s = with_admin_read(unreadable);
        assert_eq!((s.host.as_deref(), s.port, s.config_unreadable), (Some("10.0.0.9"), Some(1883), false));
        *ADMIN_READ.lock().unwrap() = None;
    }

    #[test]
    fn the_older_gateway_is_offered_an_update() {
        assert_eq!(legacy_version(Some("quakestring/sentient-gateway:3.7.10")), "3.7.10 (the older Python gateway)");
        assert_eq!(legacy_version(Some("quakestring/sentient-gateway:latest")), "the older Python gateway");
        assert_eq!(legacy_version(None), "the older Python gateway");
        let help = legacy_update_help();
        assert!(help.contains("What does not carry over") && help.contains("converters"));
        // It is an update, never anything else to the user.
        assert!(!help.to_lowercase().contains("migrat"));
        let s = status_of_line("installed=false legacy=example-old-gw legacy_image=quakestring/sentient-gateway:3.7.10");
        assert_eq!((s.installed, s.legacy.as_deref(), s.legacy_image.as_deref()), (false, Some("example-old-gw"), Some("quakestring/sentient-gateway:3.7.10")));
    }

    /// "Remove the Gateway" that went through leaves nothing of the last
    /// install in the form (an rc6 VM still had the old token there).
    #[test]
    fn a_removal_clears_the_install_form() {
        assert!(clears_form(true, &JobState::Done("Removed.".into())));
        assert!(!clears_form(true, &JobState::Failed("docker rm failed".into())));
        assert!(!clears_form(false, &JobState::Done("Started.".into())));
        let v = cleared_values("127.0.0.1", "1883");
        let get = |k: &str| v.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!((get("host").as_str(), get("port").as_str()), ("127.0.0.1", "1883"));
        for k in ["token", "password", "password2"] {
            assert!(get(k).is_empty(), "{k}");
        }
        // On a server: its removal and its install, nothing else.
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(job_clears_form(&args(&["gateway-remove", "--delete-data"])));
        assert!(job_clears_form(&args(&["gateway-install", "10.0.0.5", "1883", "--staged"])));
        assert!(job_clears_form(&args(&["gateway-install-native", "10.0.0.5", "1883", "--staged"])));
        assert!(!job_clears_form(&args(&["gateway-control", "stop"])));
        assert!(!job_clears_form(&[]));
    }

    #[test]
    fn runs_as_offers_only_what_the_server_runs() {
        let can = |line: &str, detected| {
            let kv: std::collections::HashMap<String, String> = line.split(' ').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
            CanRun::of_line(&|k| kv.get(k).cloned().unwrap_or_default(), detected)
        };
        // Both: a choice, native first.
        let both = install_runs_as(false, &can("docker=true native=deb/amd64", None), None, "PLANT_B").unwrap();
        assert_eq!(both.ways, vec![RunsAs::Native, RunsAs::Docker]);
        // One: named, and the (i) says why not the other.
        let native = install_runs_as(false, &can("docker=false native=arch/x86_64", None), None, "PLANT_B").unwrap();
        assert_eq!(native.ways, vec![RunsAs::Native]);
        assert!(native.value.contains("sentient-gateway.service") && native.help.contains("Docker is not on PLANT_B"), "{native:?}");
        let docker = install_runs_as(false, &can("docker=true native=no/systemd", None), None, "PLANT_B").unwrap();
        assert_eq!(docker.ways, vec![RunsAs::Docker]);
        assert!(docker.value.starts_with("Docker container") && docker.help.contains("it needs systemd"), "{docker:?}");
        // Neither: why, for the disabled Install.
        let none = install_runs_as(false, &can("docker=false native=no/distro", None), None, "PLANT_B").unwrap_err();
        assert!(none.contains("a package for this Linux") && none.contains("Docker is not on PLANT_B"), "{none}");
        // An older agent says nothing of packages: the server's system does.
        assert_eq!(install_runs_as(false, &can("docker=true", Some(("ubuntu", "x86_64"))), None, "B").unwrap().ways, vec![RunsAs::Native, RunsAs::Docker]);
        assert_eq!(install_runs_as(false, &can("", None), None, "B").unwrap().ways, vec![RunsAs::Docker]);
        // One native there already: a further one runs in Docker, with why.
        let second = install_runs_as(false, &can("docker=true native=deb/amd64", None), Some("Line 1"), "PLANT_B").unwrap();
        assert_eq!(second.ways, vec![RunsAs::Docker]);
        assert!(second.native_off.unwrap().contains("Line 1"));
        assert!(install_runs_as(false, &can("docker=false native=deb/amd64", None), Some("Line 1"), "PLANT_B").unwrap_err().contains("Line 1"));
        let win = install_runs_as(true, &can("docker=false", None), None, "PLANT_B").unwrap();
        assert!(win.ways.is_empty() && win.value.starts_with("Windows service"));
    }

    #[test]
    fn the_versions_offered_fit_the_way_chosen() {
        let can = CanRun { docker: Some(true), native: sentient_installer_core::gateway_package::of_word("deb/amd64") };
        let deb = |v: &str| sentient_installer_core::releases::Asset { name: format!("sentient-gateway_{v}-1_amd64.deb"), browser_download_url: String::new(), size: 1, digest: None };
        let o = |v: &str, package: bool, image: bool| Offer { page: "https://example.com".into(), packages: package.then(|| deb(v)).into_iter().collect(), image_missing: !image, ..offer(v, true) };
        let all = [o("4.19.1", true, false), o("4.18.7", true, true), o("4.13.0", false, true)];
        let list = |windows, way| installable(&all, windows, way, &can).into_iter().map(|o| o.version).collect::<Vec<_>>();
        assert_eq!(list(false, Some(RunsAs::Native)), ["4.19.1", "4.18.7"]);
        assert_eq!(list(false, Some(RunsAs::Docker)), ["4.18.7", "4.13.0"]);
        assert_eq!(list(true, None).len(), 3);
    }

    #[test]
    fn a_version_older_than_sentient_needs_is_marked() {
        let c = sentient_installer_core::compatibility::Compatibility::carried();
        let need = needed(&c, "4.4.3.27", "127.0.0.1");
        assert!(version_label(&offer("4.18.7", true), need.as_ref()).contains("older than SENTIENT 4.4.3.27 needs"));
        assert_eq!(version_label(&offer("4.19.0", true), need.as_ref()), "4.19.0 · 2026-11-17");
        // Another computer's SENTIENT, or none here: nothing is claimed.
        assert_eq!(needed(&c, "4.4.3.27", "10.0.0.5"), None);
        assert_eq!(needed(&c, "", "localhost"), None);
    }

    #[test]
    fn a_compose_file_says_what_is_still_to_type() {
        let full = Connection { host: Some("a.example".into()), port: Some(1883), token: Some("Q1w2E3r4".into()), docker_host: false, version: None };
        let note = |c: Connection| import_note("docker-compose.yml", &Ok(Some(c)));
        let (tone, m) = note(full.clone());
        assert!(tone == Tone::Good && m == "Filled in from docker-compose.yml." && !m.contains("Q1w2"), "{m}");
        let (tone, m) = note(Connection { host: None, docker_host: true, token: None, ..full });
        assert!(tone == Tone::Warn && m.contains("check SENTIENT host") && m.contains("no access token"), "{m}");
        assert!(import_note("x.yml", &Ok(None)).0 == Tone::Bad);
        assert!(import_note("x.yml", &Err("gone".into())).1.contains("gone"));
    }

    /// An image not on Docker Hub holds back the container only; a release
    /// without this system's package, the service only.
    #[test]
    fn each_way_is_blocked_by_its_own_file() {
        let can = CanRun { docker: Some(true), native: sentient_installer_core::gateway_package::of_word("deb/arm64") };
        let runs = install_runs_as(false, &can, None, "PLANT_B");
        let asset = |name: &str| sentient_installer_core::releases::Asset { name: name.into(), browser_download_url: String::new(), size: 1, digest: None };
        let mut o = Offer { packages: vec![asset("sentient-gateway_4.19.1-1_arm64.deb")], image_missing: true, ..offer("4.19.1", false) };
        assert_eq!(install_blocker(false, &runs, Some(RunsAs::Native), &can, Some(&o), "PLANT_B"), None);
        assert!(install_blocker(false, &runs, Some(RunsAs::Docker), &can, Some(&o), "PLANT_B").unwrap().contains("not published"));
        o.packages = vec![asset("sentient-gateway_4.19.1-1_amd64.deb")];
        o.image_missing = false;
        assert_eq!(install_blocker(false, &runs, Some(RunsAs::Native), &can, Some(&o), "PLANT_B").as_deref(), Some("Gateway 4.19.1 has no package for PLANT_B."));
        assert_eq!(install_blocker(false, &runs, Some(RunsAs::Docker), &can, Some(&o), "PLANT_B"), None);
    }

    fn offer(v: &str, installer: bool) -> Offer {
        let asset = sentient_installer_core::releases::Asset { name: format!("SentientGatewaySetup-{v}.exe"), browser_download_url: String::new(), size: 1, digest: None };
        Offer { version: v.into(), date: "2026-11-17".into(), notes: String::new(), page: String::new(), installer: installer.then_some(asset), checksum: None, packages: Vec::new(), deltas: Vec::new(), sums: None, image_missing: false, local: None }
    }

    #[test]
    fn the_gateway_line_on_update_and_setup() {
        let o = offer("4.16.3", false);
        // Ours in Docker, older: an update that keeps its volumes.
        let docker = status_of_line("installed=true version=4.16.1 kind=docker container=sentient-gateway managed=true");
        let u = gateway_update(&docker, Some(&o), false).unwrap();
        assert_eq!((u.version.as_str(), u.why.is_none(), u.older), ("4.16.3", true, false));
        assert!(u.about.starts_with("4.16.1 to 4.16.3.") && u.about.contains("volumes"));
        // Up to date, or no offer: no line to update.
        assert!(gateway_update(&status_of_line("installed=true version=4.16.3 kind=docker container=sentient-gateway managed=true"), Some(&o), false).is_none());
        assert!(gateway_update(&docker, None, false).is_none());
        // A version not known is never compared.
        assert!(gateway_update(&status_of_line("installed=true kind=docker container=sentient-gateway managed=true"), Some(&o), false).is_none());
        // A package service: updated from the release's packages; without
        // their list the line is there, greyed with its reason.
        let native = status_of_line("installed=true version=4.16.1 kind=service service=sentient-gateway.service program=/usr/bin/sentient-gateway package=sentient-gateway");
        assert!(gateway_update(&native, Some(&o), false).unwrap().why.unwrap().contains("package manager"));
        let deb = sentient_installer_core::releases::Asset { name: "sentient-gateway_4.16.3-1_amd64.deb".into(), browser_download_url: String::new(), size: 1, digest: None };
        assert!(gateway_update(&native, Some(&Offer { packages: vec![deb], ..o.clone() }), false).unwrap().why.is_none());
        // Windows service: needs the release's installer.
        let win = status_of_line("installed=true version=4.16.1 kind=windows-service managed=true");
        assert!(gateway_update(&win, Some(&o), true).unwrap().why.is_some());
        assert!(gateway_update(&win, Some(&offer("4.16.3", true)), true).unwrap().why.is_none());
        // The older Python gateway alone: always its update (not on Windows).
        let older = status_of_line("installed=false legacy=example-old-gw legacy_image=quakestring/sentient-gateway:latest");
        let u = gateway_update(&older, Some(&o), false).unwrap();
        assert!(u.older && u.why.is_none() && u.about.contains("example-old-gw"));
        assert!(!u.about.to_lowercase().contains("migrat"));
        assert!(gateway_update(&older, Some(&o), true).unwrap().why.is_some());
        // Nothing here at all: no line.
        assert!(gateway_update(&status_of_line("installed=false"), Some(&o), false).is_none());
        assert!(gateway_summary(&status_of_line("installed=false"), Some(true)).is_none());
        assert_eq!(gateway_summary(&docker, Some(true)).unwrap().1.map(|p| p.1), Some("Up to date"));
        assert_eq!(gateway_summary(&docker, None).unwrap().0, "4.16.1 installed. Checking…");
    }

    #[test]
    fn the_update_steps_match_the_engines_names() {
        let p = update_plan(true, "", "4.16.3");
        assert!(p[0].matches("Pulling quakestring/sentient-gateway-rs:4.16.3"));
        assert!(p[1].matches("Backing up the gateway's configuration to the volume gw-config-backup-x"));
        assert!(p[2].matches("Stopping the older gateway (st-gateway)"));
        assert!(p[3].matches("Starting Sentient Gateway 4.16.3"));
        assert!(p[5].matches("Removing the older gateway's container (st-gateway-older-x)"));
        for kind in ["windows-service", "service"] {
            let w = update_plan(false, kind, "4.16.3");
        assert!(w[0].matches("Downloading Sentient Gateway 4.16.3 (24 MB)") && w[1].matches("Installing Sentient Gateway 4.16.3"));
        }
        assert!(update_plan(false, "docker", "4.16.3")[0].matches("Pulling quakestring/sentient-gateway-rs:4.16.3"));
    }
}

/// The gateway's config file as the card shows it: an older file's name
/// (the legacy one) is never shown, its folder is.
pub fn shown_config_path(path: &str) -> String {
    let legacy = ["tb", "_gateway.json"].concat();
    match path.strip_suffix(&legacy) {
        Some(dir) => format!("{} (the gateway's config file there)", dir.trim_end_matches(['/', '\\'])),
        None => path.to_string(),
    }
}
