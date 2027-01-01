// Copyright © 2016-2026 The SENTIENT Authors

//! Update: install a newer SENTIENT. Native installs update from a package
//! folder (the offline bundle of the new release); Docker installs pull the
//! image. On Windows the update is safe: the database is copied, the schema
//! changes are dry-run first, and a failure puts the previous version back
//! (crate::updating). What the last update replaced is kept until the next
//! one, and "Roll back last update" goes back to it.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::{Icon, IconName, 
    ActiveTheme, Disableable as _, h_flex, v_flex,
    button::ButtonVariants as _,
    menu::PopupMenuItem,
};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;

use sentient_installer_core::native::safe_update::RollbackPoint;
use sentient_installer_core::stack::Flavor;

use crate::installation::{Engine, InstallationRecord};
use crate::online::Version;
use sentient_installer_core::releases::{self, Move};
use crate::jobs::{Job, JobState};
use crate::ui::{self, Tone};
use crate::updates::UpdateState;
use sentient_installer_core::releases::Channel;
use sentient_installer_core::licence_version::{self, Licence, LicenceRead};
use crate::manager::licence_gate;

pub struct UpdatePage {
    record: Option<InstallationRecord>,
    package: Option<PathBuf>,
    accept_breaking: bool,
    /// What the last update replaced: None while it is being looked up.
    rollback: Option<Result<Option<RollbackPoint>, String>>,
    /// What the update channel offers (shared with the notice bar).
    updates: Entity<UpdateState>,
    /// The published versions to choose from (None while looking). When the
    /// list cannot be read the page offers the channel's newest alone.
    versions: Option<Result<Vec<Version>, String>>,
    /// Docker: the version the container runs (crate::installation::
    /// running_version), read in the background; None until read or when
    /// it does not say.
    running: Option<String>,
    job: Entity<Job>,
    /// Installing a new Platform Manager.
    manager_job: Entity<Job>,
    /// The gateway on this computer (None while it is read), and its
    /// update (crate::manager::gateway::gateway_update).
    gateway: Option<crate::gateways::List>,
    /// The one last updated, of several (its id): the progress is about it.
    gateway_id: Option<String>,
    /// The version it goes to.
    gateway_to: String,
    gateway_job: Entity<Job>,
    /// Applying the changes for this installation (crate::changes).
    changes_job: Entity<Job>,
    /// The operator chose "Later" for those changes.
    changes_later: bool,
    /// The update or roll back shown in place of the page
    /// (crate::manager::jobview) until "Back to Update": its title.
    run_title: Option<String>,
    /// The release notes shown in place of the update rows ("What's new").
    /// The licence's allowed versions, read without a sign-in from
    /// SENTIENT's database (crate::licence::read_versions); None while read,
    /// or when it cannot be read that way (then Update signs in first).
    licence: Option<Licence>,
    /// What a sign-in from this page found (or that it was cancelled).
    licence_signed: Option<LicenceRead>,
    /// Screens: open the licence check of Update on the first frame
    /// (SPM_DEBUG_LICENCE_DIALOG=<version>; "cancelled" in
    /// SPM_DEBUG_LICENCE_SIGNED shows the could-not-be-checked dialog).
    debug_gate: Option<String>,
    /// Native Linux: this computer's C library and system, read once (an
    /// update whose server needs a newer glibc is not offered).
    libc: sentient_installer_core::glibc::Libc,
    os_name: String,
    _observe: Subscription,
    _observe_updates: Subscription,
    _observe_manager: Subscription,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

/// Which product's notes "What's new" shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Product {
    Manager,
    Sentient,
}

impl UpdatePage {
    /// `manager_job`: the Platform Manager's own update, kept by the window so
    /// it outlives this screen (the notice above every screen shows it too).
    pub fn new(record: Option<InstallationRecord>, updates: Entity<UpdateState>, manager_job: Entity<Job>, cx: &mut Context<Self>) -> Self {
        let job = cx.new(|_| Job::new());
        let _observe = cx.observe(&job, |page: &mut Self, job, cx| {
            match job.read(cx).state() {
                JobState::Done(_) => {
                    page.record = InstallationRecord::load();
                    page.refresh_rollback(cx);
                }
                JobState::Failed(_) => page.refresh_rollback(cx),
                _ => {}
            }
            cx.notify();
        });
        let _observe_updates = cx.observe(&updates, |_, _, cx| cx.notify());
        let _observe_manager = cx.observe(&manager_job, |_, _, cx| cx.notify());
        // Opening the screen looks, unless a check answered in the last 30 minutes.
        updates.update(cx, |u, cx| {
            if u.stale() {
                u.check(cx);
            }
        });
        let gateway_job = cx.new(|_| Job::new());
        let _observe_gateway = cx.observe(&gateway_job, |page: &mut Self, job, cx| {
            if !job.read(cx).is_running() {
                page.refresh_gateway(cx);
                page.updates.update(cx, |u, cx| u.check(cx));
            }
            cx.notify();
        });
        let changes_job = cx.new(|_| Job::new());
        let _observe_changes = cx.observe(&changes_job, |page: &mut Self, job, cx| {
            if !job.read(cx).is_running() {
                page.record = InstallationRecord::load();
            }
            cx.notify();
        });
        let native_linux = cfg!(target_os = "linux") && record.as_ref().is_some_and(|r| r.platform().needs_package());
        let (libc, os_name) = if native_linux {
            (sentient_installer_core::glibc::local(), sentient_installer_core::glibc::local_os_name())
        } else {
            (Default::default(), String::new())
        };
        let mut page = Self {
            libc,
            os_name,
            record,
            package: None,
            accept_breaking: false,
            rollback: None,
            updates,
            versions: None,
            running: None,
            job,
            manager_job,
            gateway: None,
            gateway_id: None,
            gateway_to: String::new(),
            gateway_job,
            changes_job,
            changes_later: false,
            run_title: None,
            licence: None,
            licence_signed: if cfg!(debug_assertions) && std::env::var("SPM_DEBUG_LICENCE_SIGNED").is_ok_and(|v| v == "cancelled") {
                Some(LicenceRead::Failed("cancelled".into()))
            } else {
                None
            },
            debug_gate: std::env::var("SPM_DEBUG_LICENCE_DIALOG").ok().filter(|_| cfg!(debug_assertions)),
            _observe,
            _observe_updates,
            _observe_manager,
            _subs: vec![_observe_changes, _observe_gateway],
            _tasks: vec![],
        };
        page.refresh_rollback(cx);
        page.refresh_versions(cx);
        page.refresh_gateway(cx);
        page.refresh_licence(cx);
        page
    }

    /// Read the licence's allowed versions without a sign-in (in the
    /// background). Native Linux without administrator rights would ask for
    /// the password: left unread, Update signs in to SENTIENT instead.
    fn refresh_licence(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        if crate::dbstatus::needs_admin(&record) && !crate::rootjob::is_root() {
            return;
        }
        self._tasks.push(cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { crate::licence::read_versions(&record) }).await;
            this.update(cx, |p, cx| {
                p.licence = got;
                cx.notify();
            })
            .ok();
        }));
    }

    /// What is known of the licence now (crate::manager::licence_gate).
    fn licence_read(&self) -> LicenceRead {
        let key = crate::licence::Target::Local(None).key();
        match (&self.licence_signed, licence_gate::known(&key, self.licence.as_ref())) {
            (Some(r @ LicenceRead::Read(_)), _) => r.clone(),
            (_, k @ LicenceRead::Read(_)) => k,
            (Some(f), _) => f.clone(),
            _ => LicenceRead::NotRead,
        }
    }

    /// Update to `version` (build version `build`) once the licence check
    /// allows it and it is confirmed: `go` runs the update.
    fn gated(&mut self, version: String, build: String, go: Rc<dyn Fn(&mut App)>, window: &mut Window, cx: &mut Context<Self>) {
        let (installed, read) = (self.installed(), self.licence_read());
        let normal: Rc<dyn Fn(&mut Window, &mut App)> = {
            let (v, b, go) = (version.clone(), build.clone(), go.clone());
            Rc::new(move |window: &mut Window, cx: &mut App| {
                licence_gate::confirm_update(t!("this computer"), &v, &installed, &read, &b, go.clone(), window, cx);
            })
        };
        self.guarded(version, build, normal, go, window, cx);
    }

    /// The same, already confirmed (the version dialog).
    fn gated_asked(&mut self, version: String, build: String, go: Rc<dyn Fn(&mut App)>, window: &mut Window, cx: &mut Context<Self>) {
        let now = go.clone();
        self.guarded(version, build, Rc::new(move |_: &mut Window, cx: &mut App| now(cx)), go, window, cx);
    }

    fn guarded(&mut self, version: String, build: String, normal: Rc<dyn Fn(&mut Window, &mut App)>, go: Rc<dyn Fn(&mut App)>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let ask = licence_gate::Ask {
            target: crate::licence::Target::Local(self.record.clone()),
            place: t!("this computer").into(),
            version,
            build,
            normal,
            anyway: Rc::new(move |_: &mut Window, cx: &mut App| go(cx)),
            learned: Rc::new(move |r, cx| {
                this.update(cx, |p, cx| {
                    p.licence_signed = Some(r);
                    cx.notify();
                })
                .ok();
            }),
        };
        licence_gate::guard(Rc::new(ask), self.licence_read(), window, cx);
    }

    /// A page action as `go` for [`Self::gated`].
    fn runs(&self, f: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> Rc<dyn Fn(&mut App)> {
        let this = cx.entity().downgrade();
        Rc::new(move |cx: &mut App| {
            this.update(cx, |p, cx| f(p, cx)).ok();
        })
    }

    /// Read the gateway here (in the background).
    fn refresh_gateway(&mut self, cx: &mut Context<Self>) {
        self._tasks.push(cx.spawn(async move |this, cx| {
            let s = cx.background_executor().spawn(async { crate::manager::gateway::local_brief() }).await;
            this.update(cx, |p, cx| {
                p.gateway = Some(s);
                cx.notify();
            })
            .ok();
        }));
    }

    /// The gateway `id` to `offer`: another release, or a file at hand.
    fn start_gateway_to(&mut self, id: Option<String>, offer: sentient_installer_core::gateway::Offer, cx: &mut Context<Self>) {
        let one = id.as_ref().and_then(|id| self.gateway.as_ref().and_then(|l| l.get(id))).map(|i| i.status.clone());
        let (older, kind) = (one.is_none(), one.map(|s| s.kind()).unwrap_or_default());
        self.gateway_id = id.clone();
        self.gateway_to = offer.version.clone();
        let plan = crate::manager::gateway::update_plan(older, kind, &offer.version);
        let plan = if offer.local.is_some() { crate::manager::gateway::steps_from_file(plan) } else { plan };
        self.gateway_job.update(cx, |job, _| {
            job.set_plan(plan);
            job.set_cancellable();
        });
        self.gateway_job.update(cx, |job, cx| job.start("Updating the gateway", move |sink| crate::manager::gateway::update_here(&sink, &offer, id.as_deref()), cx));
        cx.notify();
    }

    /// Update the gateway to the offered release (gateway::update: the
    /// older Python gateway is carried to the Rust one the same way).
    /// `id`: which one, of those here.
    fn start_gateway_update(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let Some(offer) = self.updates.read(cx).found.as_ref().and_then(|f| f.gateway.as_ref().ok().cloned().flatten()) else { return };
        self.start_gateway_to(id, offer, cx);
    }

    /// Read which version the Docker container runs (the tag may be
    /// "latest").
    fn refresh_running(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone().filter(|r| r.engine == Engine::Docker) else { return };
        let task = cx.spawn(async move |this, cx| {
            let running = cx.background_executor().spawn(async move { crate::installation::running_version(&record) }).await;
            this.update(cx, |page, cx| {
                page.running = running;
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    fn refresh_versions(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        let native = record.platform().needs_package();
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    // Renders: a canned list, SPM_DEBUG_VERSIONS=4.4.0.3,4.4.0.2.
                    #[cfg(debug_assertions)]
                    if let Ok(list) = std::env::var("SPM_DEBUG_VERSIONS") {
                        return Ok(list.split(',').map(|v| Version { version: v.into(), date: "2026-11-17".into(), summary: String::new() }).collect());
                    }
                    crate::online::versions(native)
                })
                .await;
            this.update(cx, |page, cx| {
                page.versions = Some(found);
                // Renders: a version picked (SPM_DEBUG_UPDATE_OTHER=<version>).
                #[cfg(debug_assertions)]
                if let Ok(v) = std::env::var("SPM_DEBUG_UPDATE_OTHER") {
                    page.ask_version(v, cx);
                }
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    /// Native Linux: why SENTIENT `version` cannot run on this computer's
    /// glibc (`min_glibc`: its manifest's, when read; else the release
    /// table). None: it can, or it is not known.
    fn glibc_block(&self, version: &str, min_glibc: Option<&str>) -> Option<String> {
        use sentient_installer_core::glibc;
        let r = self.record.as_ref()?;
        if !cfg!(target_os = "linux") || !r.platform().needs_package() {
            return None;
        }
        glibc::decide(version, glibc::min_glibc(min_glibc, version), &self.libc, &self.os_name, glibc::Here::Computer).blocked().map(str::to_string)
    }

    /// The next update or roll back: its title and steps, shown from the
    /// first frame.
    fn plan_run(&mut self, title: String, plan: Vec<sentient_installer_core::progress::PlanStep>, cx: &mut Context<Self>) {
        self.run_title = Some(title);
        self.job.update(cx, |job, _| {
            job.set_plan(plan);
            job.set_label("Updating SENTIENT");
            job.set_on_page(true);
        });
    }

    fn shape(&self) -> crate::jobplan::Shape {
        self.record.as_ref().map(crate::jobplan::Shape::of).unwrap_or_default()
    }

    /// The version updates compare with: what the container runs (Docker),
    /// else the recorded one.
    fn installed(&self) -> String {
        self.running.clone().or_else(|| self.record.as_ref().map(|r| r.sentient_version.clone())).unwrap_or_default()
    }

    /// The version as shown: "4.4.0.3 (image tag latest)".
    fn shown(&self) -> Option<String> {
        self.record.as_ref().map(|r| crate::headless::shown_from(r, self.running.as_deref()))
    }

    /// Docker: what moving to `version` does (crate::updating::docker_step).
    fn docker_step(&self, version: &str) -> Option<crate::updating::DockerStep> {
        let r = self.record.as_ref().filter(|r| r.engine == Engine::Docker)?;
        let tag = sentient_installer_core::distro::docker_ops::image_tag(&r.stack.image);
        Some(crate::updating::docker_step(version, self.running.as_deref(), tag, r.stack.external.is_some()))
    }

    /// Install `version` (a release number, also its tag): pull its image or
    /// download its package.
    fn install_version(&mut self, version: String, cx: &mut Context<Self>) {
        let docker = self.record.as_ref().is_some_and(|r| r.engine == Engine::Docker);
        if docker { self.run_docker_to(version, cx) } else { self.run_download(version, cx) }
    }

    /// Docker: update to `version` (its image pulled), and the compose file
    /// then names its tag; the version it runs already only changes the tag
    /// (crate::updating::docker_step).
    fn run_docker_to(&mut self, version: String, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        let target = retag(&record.stack.image, &version);
        let accept = self.accept_breaking;
        let how = self.docker_step(&version).unwrap_or(crate::updating::DockerStep::Update);
        let title = if how == crate::updating::DockerStep::QuickPin {
            t!("Pinning SENTIENT {version} to its image tag", version = version)
        } else {
            t!("Updating SENTIENT {installed} to {version}", installed = self.installed(), version = version)
        };
        self.plan_run(title, crate::jobplan::docker_to(self.shape(), &version, how), cx);
        self.job.update(cx, |job, cx| {
            job.set_cancellable();
            job.start("Updating SENTIENT", move |sink| crate::updating::run_to(record, None, Some(&target), accept, sink).map(|_| ()), cx)
        });
    }

    /// Download the release tagged `tag` from the releases repository, then
    /// update to it.
    fn run_download(&mut self, version: String, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        let accept = self.accept_breaking;
        self.plan_run(t!("Updating SENTIENT {installed} to {version}", installed = self.installed(), version = version), crate::jobplan::update(self.shape(), Some(&version), Some(&version)), cx);
        self.job.update(cx, |job, cx| {
            job.set_cancellable();
            job.start("Downloading SENTIENT",
                move |sink| {
                    let (_, dir) = crate::online::download(Some(&version), Some(&record), &sink)?;
                    if crate::rootjob::needed(&record) {
                        let mut args = vec!["update".to_string(), dir.display().to_string()];
                        if accept {
                            args.push("--accept-breaking".into());
                        }
                        crate::rootjob::run(&args, &sink).map(|_| ())
                    } else {
                        crate::updating::run(record, Some(&dir), accept, sink).map(|_| ())
                    }
                },
                cx,
            )
        });
    }

    fn refresh_rollback(&mut self, cx: &mut Context<Self>) {
        self.refresh_running(cx);
        let Some(record) = self.record.clone() else { return };
        self.rollback = None;
        let task = cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { crate::updating::rollback_point(&record) }).await;
            this.update(cx, |page, cx| {
                page.rollback = Some(result);
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    fn confirm_rollback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(Some(point))) = &self.rollback else { return };
        let clickhouse = self.record.as_ref().is_some_and(|r| r.flavor() == Flavor::Clickhouse);
        let this = cx.entity().downgrade();
        let text = t!(
            "SENTIENT stops and starts again as {version}, on the database copied just before that update. \
             Everything written since the update (telemetry, alarms, users, dashboards and other changes) is no longer in use; \
             the current database is kept aside under Kept on the Migration screen until you remove it.{clickhouse_note} \
             If the previous version does not start, the current one is put back and started again.",
            version = point.describe(),
            clickhouse_note = if clickhouse { format!(" {}", t!("The telemetry history in ClickHouse is not rolled back: it keeps what was recorded since the update.")) } else { String::new() }
        );
        crate::modal::alert(window, cx, move |dialog, _, _| {
            let this = this.clone();
            dialog.title(t!("Roll back the last update")).description(text.clone()).confirm().ok_text(t!("Roll back")).on_ok(move |_, _, cx| {
                this.update(cx, |page, cx| page.run_rollback(cx)).ok();
                true
            })
        });
    }

    fn run_rollback(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        self.plan_run(t!("Rolling back the last update").into(), crate::jobplan::rollback(self.shape()), cx);
        if crate::rootjob::needed(&record) {
            let args = vec!["rollback".to_string()];
            self.job.update(cx, |job, cx| job.start("Rolling SENTIENT back", move |sink| crate::rootjob::run(&args, &sink).map(|_| ()), cx));
        } else {
            self.job.update(cx, |job, cx| job.start("Rolling SENTIENT back", move |sink| crate::updating::rollback(record, sink).map(|_| ()), cx));
        }
    }

    fn choose_package(&mut self, cx: &mut Context<Self>) {
        let start = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from);
        let rx = crate::chooser::open(
            cx,
            crate::chooser::Ask { title: t!("Choose the SENTIENT package folder"), start: start.as_deref(), directory: true },
            PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(t!("Use this package").into()) },
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            this.update(cx, |page, cx| {
                if let Some(dir) = paths.into_iter().next() {
                    page.ask_package(dir, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Update from the package folder: the licence check for the version it
    /// names, then [`Self::run`] (the dialog asked already).
    fn gate_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let go = self.runs(|p, cx| p.run(cx), cx);
        match self.package.as_deref().and_then(crate::updating::package_version) {
            Some(v) => self.gated_asked(v.clone(), licence_version::build_version(None, &v), go, window, cx),
            None => go(cx),
        }
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        let package = self.package.clone();
        let accept = self.accept_breaking;
        let to = package.as_deref().and_then(crate::updating::package_version);
        let title = match &to {
            Some(v) => t!("Updating SENTIENT {installed} to {version}", installed = self.installed(), version = v),
            None => t!("Updating SENTIENT").to_string(),
        };
        self.plan_run(title, crate::jobplan::update(self.shape(), None, to.as_deref()), cx);
        if crate::rootjob::needed(&record) {
            let mut args = vec!["update".to_string()];
            args.extend(package.map(|p| p.display().to_string()));
            if accept {
                args.push("--accept-breaking".into());
            }
            self.job.update(cx, |job, cx| {
                job.set_cancellable();
                job.start("Updating SENTIENT", move |sink| crate::rootjob::run(&args, &sink).map(|_| ()), cx)
            });
        } else {
            self.job.update(cx, |job, cx| {
                job.set_cancellable();
                job.start("Updating SENTIENT", move |sink| crate::updating::run(record, package.as_deref(), accept, sink).map(|_| ()), cx)
            });
        }
    }
}

pub(crate) use crate::maintenance_ops::retag;

impl UpdatePage {
    /// A version picked in "Other version": what moving to it does, then
    /// the licence check and the update (or going back, or only the tag).
    fn ask_version(&mut self, version: String, cx: &mut Context<Self>) {
        use crate::updating::DockerStep;
        let installed = self.installed();
        let docker = self.record.as_ref().is_some_and(|r| r.engine == Engine::Docker);
        let date = match &self.versions {
            Some(Ok(l)) => l.iter().find(|v| v.version == version).map(|v| v.date.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        let movement = releases::movement(&version, &installed);
        let pin = movement == Move::Same && self.docker_step(&version) == Some(DockerStep::QuickPin);
        let tag = self.record.as_ref().map(|r| sentient_installer_core::distro::docker_ops::image_tag(&r.stack.image).to_string()).unwrap_or_default();
        let floating = docker && !releases::is_numbered(&tag);
        let external = self.record.as_ref().is_some_and(|r| r.stack.external.is_some());
        let build = licence_version::build_version(None, &version);
        let v = &version;
        let about = match movement {
            _ if pin => t!("runs now under the image tag {tag}: only the tag changes, SENTIENT restarts once, no update and no database copy", tag = tag),
            Move::Older => older_text(&installed, v),
            _ if floating && external && !date.is_empty() => t!("pulls quakestring/sentient:{version}, released {date}; it runs as :{tag}, the tag your compose file names", version = v, date = date, tag = tag),
            _ if floating && external => t!("pulls quakestring/sentient:{version}; it runs as :{tag}, the tag your compose file names", version = v, tag = tag),
            _ if floating && !date.is_empty() => t!("pulls quakestring/sentient:{version}, released {date}, and the compose file names it instead of :{tag}", version = v, date = date, tag = tag),
            _ if floating => t!("pulls quakestring/sentient:{version}, and the compose file names it instead of :{tag}", version = v, tag = tag),
            _ if docker => pulls(v, &date),
            _ => downloaded(&date),
        };
        let about = first_upper(&about);
        let ok = match movement {
            _ if pin => t!("Pin to {version}", version = v),
            Move::Older => t!("Go back to {version}", version = v),
            _ => t!("Update to {version}", version = v),
        };
        let this = cx.entity().downgrade();
        let go = {
            let (version, build) = (version.clone(), build.clone());
            Rc::new(move |accept: bool, window: &mut Window, cx: &mut App| {
                let (v, b) = (version.clone(), build.clone());
                this.update(cx, |p, cx| {
                    p.accept_breaking = accept;
                    if pin {
                        return p.install_version(v, cx);
                    }
                    let v2 = v.clone();
                    let run = p.runs(move |p, cx| p.install_version(v2.clone(), cx), cx);
                    p.gated_asked(v, b, run, window, cx);
                })
                .ok();
            })
        };
        let ask = VersionAsk {
            product: ui::Product::Sentient,
            name: "SENTIENT".into(),
            from: self.shown().unwrap_or_default(),
            why: self.glibc_block(&version, None).filter(|_| !pin),
            breaking: !pin,
            pill: (!pin).then(|| licence_gate::pill_of(&self.licence_read(), &build)),
            to: version,
            about,
            ok: ok.into(),
            go,
        };
        cx.defer(move |cx| open_version_dialog(ask, cx));
    }

    /// The same for a package folder chosen with "Update from a file".
    fn ask_package(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let to = crate::updating::package_version(&dir);
        self.package = Some(dir.clone());
        let build = to.as_ref().map(|v| licence_version::build_version(None, v));
        let this = cx.entity().downgrade();
        let ask = VersionAsk {
            product: ui::Product::Sentient,
            name: "SENTIENT".into(),
            from: self.shown().unwrap_or_default(),
            to: to.as_ref().map(|v| format!("{v} · {}", dir.display())).unwrap_or_else(|| dir.display().to_string()),
            about: if cfg!(windows) {
                t!("SENTIENT stops while it updates. The database is copied first, the new version's database changes are tried out before they are made, and if anything fails the previous version is put back and started.").into()
            } else {
                String::new()
            },
            pill: build.as_ref().map(|b| licence_gate::pill_of(&self.licence_read(), b)),
            why: to.as_deref().and_then(|v| self.glibc_block(v, None)),
            breaking: true,
            ok: t!("Update").into(),
            go: Rc::new(move |accept, window, cx| {
                this.update(cx, |p, cx| {
                    p.accept_breaking = accept;
                    p.gate_run(window, cx);
                })
                .ok();
            }),
        };
        cx.defer(move |cx| open_version_dialog(ask, cx));
    }

    /// "Other version" of the SENTIENT here.
    fn other_version(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.installed();
        let docker = self.record.as_ref().is_some_and(|r| r.engine == Engine::Docker);
        let read = self.licence_read();
        let list = match &self.versions {
            None => VersionList::Loading,
            Some(Err(e)) => VersionList::Failed(e.clone()),
            Some(Ok(l)) => VersionList::Got(
                l.iter()
                    .filter_map(|v| {
                        // The running one only where its tag can be pinned.
                        let same = releases::movement(&v.version, &installed) == Move::Same;
                        if same && self.docker_step(&v.version) != Some(crate::updating::DockerStep::QuickPin) {
                            return None;
                        }
                        let label = if same { t!("{version} (running)", version = v.label()) } else { format!("{}{}", v.label(), licence_gate::menu_note(&read, &licence_version::build_version(None, &v.version))) };
                        Some((v.version.clone(), label, false))
                    })
                    .collect(),
            ),
        };
        let (a, b, c) = (cx.entity().downgrade(), cx.entity().downgrade(), cx.entity().downgrade());
        version_menu(
            "sentient-other",
            "sentient-other".into(),
            list,
            busy,
            Rc::new(move |v, _, cx| {
                a.update(cx, |p, cx| p.ask_version(v, cx)).ok();
            }),
            (!docker).then(|| -> Rc<dyn Fn(&mut Window, &mut App)> {
                Rc::new(move |_, cx| {
                    b.update(cx, |p, cx| p.choose_package(cx)).ok();
                })
            }),
            Rc::new(move |cx| {
                c.update(cx, |p, cx| {
                    p.versions = None;
                    p.refresh_versions(cx);
                    cx.notify();
                })
                .ok();
            }),
        )
    }

    /// Show the release notes of `product` ("What's new").
    /// "What's new": the change log of every version between the installed
    /// one and the offered one, in a dialog.
    /// Read the record again (another page's job may have changed it).
    pub fn refresh_record(&mut self, cx: &mut Context<Self>) {
        if self.job.read(cx).is_running() {
            return;
        }
        self.record = InstallationRecord::load();
        self.refresh_rollback(cx);
        cx.notify();
    }

    pub fn show_notes(&mut self, product: Product, cx: &mut Context<Self>) {
        let u = self.updates.read(cx);
        let (offer, installed, name) = match product {
            Product::Manager => (u.manager().cloned(), crate::updates::manager_version().to_string(), "Platform Manager"),
            Product::Sentient => (u.sentient().cloned(), self.installed(), "SENTIENT"),
        };
        let Some(o) = offer else { return };
        open_notes(name, &installed, &o, cx);
    }

    /// Download and install the offered Platform Manager (B1).
    pub fn start_manager_update(&mut self, cx: &mut Context<Self>) {
        let offer = self.updates.read(cx).manager().cloned();
        start_manager_update(&self.manager_job, offer, cx);
        cx.notify();
    }

    /// "Update to <offer>": the licence check, then the update.
    fn gate_offer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(o) = self.updates.read(cx).sentient().cloned() else { return };
        let go = self.runs(|p, cx| p.start_sentient_update(cx), cx);
        self.gated(o.version.clone(), o.licence_build(), go, window, cx);
    }

    /// Update SENTIENT to the offered version.
    fn start_sentient_update(&mut self, cx: &mut Context<Self>) {
        let Some(o) = self.updates.read(cx).sentient().cloned() else { return };
        let docker = self.record.as_ref().is_some_and(|r| r.engine == Engine::Docker);
        if docker { self.run_docker_to(o.version, cx) } else { self.run_download(o.tag, cx) }
        cx.notify();
    }

    fn apply_changes(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        self.changes_later = false;
        let plan = crate::jobplan::changes(&crate::changes::pending(&record));
        self.changes_job.update(cx, |job, _| job.set_plan(plan));
        if crate::rootjob::needed(&record) {
            let args = vec!["apply-changes".to_string()];
            self.changes_job.update(cx, |job, cx| job.start("Applying the changes", move |sink| crate::rootjob::run(&args, &sink).map(|_| ()), cx));
        } else {
            self.changes_job.update(cx, |job, cx| job.start("Applying the changes", move |sink| crate::changes::apply(record, &sink).map(|_| ()), cx));
        }
    }

    /// "Update from a file…": a Setup program (started, and this window
    /// closes) or a SENTIENT package folder (updated from).
    fn update_from_file(&mut self, cx: &mut Context<Self>) {
        let start = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from);
        let rx = crate::chooser::open(
            cx,
            crate::chooser::Ask { title: t!("Choose a Setup program or a package folder"), start: start.as_deref(), directory: false },
            PathPromptOptions { files: true, directories: true, multiple: false, prompt: Some(t!("Update from this").into()) },
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |page, cx| {
                let is_setup = path.is_file()
                    && path.file_name().map(|n| n.to_string_lossy().to_lowercase()).is_some_and(|n| n.contains("setup"));
                if is_setup {
                    if std::process::Command::new(&path).spawn().is_ok() {
                        cx.quit();
                    }
                    return;
                }
                let dir = if path.is_file() { path.parent().map(|p| p.to_path_buf()).unwrap_or(path) } else { path };
                page.ask_package(dir, cx);
            })
            .ok();
        })
        .detach();
    }

    /// B4–B7: what this Platform Manager changes in the installation.
    fn changes_panel(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let record = self.record.as_ref()?;
        let job = self.changes_job.read(cx);
        let pending = crate::changes::pending(record);
        let state = job.state().clone();
        if pending.is_empty() && matches!(state, JobState::Idle) {
            return None;
        }
        if self.changes_later && matches!(state, JobState::Idle) {
            return None;
        }
        let planned = crate::changes::planned_steps(&pending);
        let n = pending.len();
        let panel = ui::panel(theme).border_color(theme.primary);
        let el = match state {
            // The run, in the shared job view (crate::manager::jobview).
            JobState::Running | JobState::Failed(_) => {
                let title = if n == 1 { t!("Applying 1 change").to_string() } else { t!("Applying {n} changes", n = n.max(1)) };
                let failed = matches!(state, JobState::Failed(_));
                let acts: Vec<AnyElement> = if failed {
                    vec![crate::ui::button("changes-retry").primary().label(t!("Try again")).on_click(cx.listener(|this, _, _, cx| this.apply_changes(cx))).into_any_element()]
                } else {
                    Vec::new()
                };
                return Some(crate::manager::jobview::JobView::new("changes", title, &self.changes_job).actions(acts).render(cx).into_any_element());
            }
            JobState::Done(_) if pending.is_empty() => {
                let acts = vec![crate::ui::button("changes-close").outline().label(t!("Close")).on_click(cx.listener(|this, _, _, cx| this.changes_job.update(cx, |j, cx| j.reset(cx)))).into_any_element()];
                return Some(
                    crate::manager::jobview::JobView::new("changes", t!("The changes for this installation"), &self.changes_job)
                        .result(ui::outcome(theme, Tone::Good, t!("The changes for this installation are applied. SENTIENT is running.")))
                        .actions(acts)
                        .render(cx)
                        .into_any_element(),
                );
            }
            _ => panel
                .child(div().font_weight(FontWeight::MEDIUM).child(if n == 1 { t!("1 change for this installation").to_string() } else { t!("{n} changes for this installation", n = n) }))
                .child(v_flex().gap_1().children(pending.iter().map(|c| h_flex().gap_2().items_start().text_sm().child("•").child(div().flex_1().min_w_0().child(c.text)))))
                .child(div().text_sm().text_color(theme.muted_foreground).child(crate::changes::effect(&pending)))
                .children(
                    ui::card_actions(theme, h_flex()
                        .gap(crate::ui::button_gap())
                        .child(crate::ui::probed(crate::ui::button("changes-later").outline().label(t!("Later")).on_click(cx.listener(|this, _, _, cx| {
                            this.changes_later = true;
                            cx.notify();
                        }))))
                        .child(crate::ui::probed(crate::ui::button("changes-apply").primary().label(t!("Apply now")).on_click(cx.listener(|this, _, _, cx| this.apply_changes(cx))))),
                )),
        };
        let _ = planned;
        Some(el.into_any_element())
    }

    /// A1–A7 and B1–B2: the channel, both products and what each offers.
    fn updates_panel(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        let u = self.updates.read(cx);
        let channel = u.prefs.channel;
        let checking = u.checking;
        let daily = u.prefs.daily;
        let last = u.last_checked();
        let found = u.found.clone();
        let this = crate::updates::manager_version();
        let installed = self.shown();
        let mjob = self.manager_job.read(cx);
        let installing = mjob.is_running();
        let mfailed = match mjob.state() {
            JobState::Failed(m) => Some(m.clone()),
            _ => None,
        };

        let seg_theme = cx.theme().clone();
        let channels = crate::ui::seg_track(&seg_theme).children(Channel::ALL.into_iter().map(|c| {
            crate::ui::seg_item(&seg_theme, SharedString::from(format!("channel-{}", c.label())), crate::i18n::tr_dyn(c.label()), c == channel).on_click(cx.listener(move |this, _, _, cx| {
                this.updates.update(cx, |u, cx| u.set_channel(c, cx));
            }))
        }));

        // The offers are from an old release list (GitHub refused): said quietly.
        let stale = self.updates.read(cx).stale_note();
        // A6/A7: neither product could be checked.
        let unreachable = found.as_ref().and_then(|f| match (&f.manager, &f.sentient) {
            (Err(e), Err(_)) | (Err(e), Ok(None)) if installed.is_none() || f.sentient.is_err() => Some(e.clone()),
            _ => None,
        });
        let manager_offer = found.as_ref().and_then(|f| f.manager.as_ref().ok().cloned().flatten());
        let sentient_offer = found.as_ref().and_then(|f| f.sentient.as_ref().ok().cloned().flatten());

        // Platform Manager row.
        let manager_row = {
            let (sub, pill): (String, Option<(Tone, &str)>) = match (&found, &manager_offer) {
                // The Microsoft Store build: the Store updates it.
                _ if crate::store::is_store() => (t!("{version} installed. {store_note}", version = this, store_note = crate::updates::store_updates()), Some((Tone::Neutral, "Microsoft Store"))),
                (None, _) if checking => (t!("{version} installed. Checking…", version = this), None),
                (None, _) => (t!("{version} installed.", version = this), Some((Tone::Neutral, t!("Not checked")))),
                (Some(f), _) if f.manager.is_err() => (t!("{version} installed.", version = this), Some((Tone::Neutral, t!("Not checked")))),
                (Some(_), None) => (t!("{version} is up to date.", version = this), Some((Tone::Good, t!("Up to date")))),
                (Some(_), Some(o)) => (
                    format!("{}{}", t!("{version} is available (this is {installed}).", version = o.version, installed = this), if o.notes.is_empty() { String::new() } else { format!(" {}", o.notes) }),
                    None,
                ),
            };
            let mut row = ProductRow::new(manager_offer.is_some(), ui::Product::Manager, "Platform Manager", sub);
            if let Some((tone, text)) = pill {
                row = row.pill(ui::pill(theme, tone, text));
            }
            if let Some(o) = &manager_offer {
                row = row.pill(ui::pill(theme, Tone::Warn, t!("Update available")));
                if let Some(n) = signature_note(theme, o, "manager") {
                    row = row.pill(n);
                }
                row = row.button(crate::ui::button("manager-notes").outline().label(t!("What's new")).on_click(cx.listener(|this, _, _, cx| this.show_notes(Product::Manager, cx))));
                if o.installer.is_some() {
                    row = row.primary(
                        crate::ui::button("manager-install")
                            .primary()
                            .label(if installing { t!("Updating") } else { t!("Update and restart") })
                            .disabled(installing || (o.unsigned && o.signing_started))
                            .on_click(cx.listener(|this, _, _, cx| this.start_manager_update(cx))),
                    );
                }
            }
            row.build(theme)
        };
        let manager_progress = (installing || mfailed.is_some()).then(|| {
            let o = manager_offer.clone();
            let title = t!("Updating the Platform Manager: {installed} to {version}. SENTIENT keeps running.", installed = this, version = o.as_ref().map(|o| o.version.clone()).unwrap_or_default());
            let acts: Vec<AnyElement> = if mfailed.is_some() {
                vec![
                    crate::ui::button("manager-close").outline().label(t!("Close")).on_click(cx.listener(|this, _, _, cx| this.manager_job.update(cx, |job, cx| job.reset(cx)))).into_any_element(),
                    crate::ui::button("manager-retry").primary().label(t!("Try again")).on_click(cx.listener(|this, _, _, cx| this.start_manager_update(cx))).into_any_element(),
                ]
            } else {
                Vec::new()
            };
            crate::manager::jobview::JobView::new("mgr-update", title, &self.manager_job).actions(acts).render(cx)
        });

        // SENTIENT row.
        let sentient_row = installed.as_ref().map(|inst| {
            let docker = self.record.as_ref().is_some_and(|r| r.engine == Engine::Docker);
            let busy = self.job.read(cx).is_running();
            let state = match (&found, &sentient_offer) {
                (None, _) if checking => Offered::Checking,
                (None, _) => Offered::NotChecked,
                (Some(f), _) if f.sentient.is_err() => Offered::NotChecked,
                (Some(_), None) => Offered::UpToDate,
                (Some(_), Some(o)) => Offered::Newer(o),
            };
            let (sub, pill) = sentient_summary(inst, state, manager_offer.is_some());
            // Nothing offered: what the licence covers, as a quiet line.
            let licence = self.licence_read();
            let licence_note = if sentient_offer.is_none() { licence_gate::row_note(&licence) } else { None };
            let mut row = ProductRow::new(sentient_offer.is_some() && manager_offer.is_none(), ui::Product::Sentient, "SENTIENT", sub);
            if let Some((tone, text)) = pill {
                row = row.pill(ui::pill(theme, tone, text));
            }
            row = match licence_note {
                Some(n) => row.line(n),
                None if sentient_offer.is_none() => row.pill(licence_gate::pill(theme, &licence, "")),
                None => row,
            };
            if let Some(o) = &sentient_offer {
                row = row.pill(ui::pill(theme, Tone::Warn, t!("Update available")));
                let first = manager_offer.is_some();
                // A Docker install pulls the image; the signed manifest is
                // what a native one downloads.
                if !docker {
                    if let Some(n) = signature_note(theme, o, "sentient") {
                        row = row.pill(n);
                    }
                }
                row = row.button(crate::ui::button("sentient-notes").outline().label(t!("What's new")).on_click(cx.listener(|this, _, _, cx| this.show_notes(Product::Sentient, cx))));
                // Docker, image not on Docker Hub yet: said instead of the button.
                // Native Linux, a glibc too old for it: said instead of the button.
                match o.blocker().filter(|_| docker).or_else(|| self.glibc_block(&o.version, o.min_glibc.as_deref())) {
                    Some(why) => row = row.line(why),
                    None => {
                        row = row.pill(licence_gate::pill(theme, &self.licence_read(), &o.licence_build())).primary(
                            crate::ui::button("sentient-update")
                                .primary()
                                .label(t!("Update to {version}", version = o.version))
                                .disabled(first || busy || (!docker && o.unsigned && o.signing_started))
                                .on_click(cx.listener(|this, _, window, cx| this.gate_offer(window, cx))),
                        );
                    }
                }
            } else {
                // The bare version: a Docker install's shown text adds "(image tag latest)".
                let inst = self.installed();
                row = row.button(crate::ui::button("sentient-notes").outline().label(t!("What's new")).on_click(move |_, _, cx| open_published_notes("SENTIENT", inst.clone(), None, NotesOf::Sentient, cx)));
            }
            row.button(self.other_version(busy, cx)).build(theme)
        });

        // The gateway here: its update (the older Python one's too).
        let gateway_offer = found.as_ref().and_then(|f| f.gateway.as_ref().ok().cloned().flatten());
        let gateway_checked = found.as_ref().map(|f| f.gateway.is_ok());
        let gw_busy = self.gateway_job.read(cx).is_running();
        // One row each; the older Python gateway only where it is alone.
        let gateways: Vec<(Option<String>, String, sentient_installer_core::gateway::Status)> = match &self.gateway {
            Some(l) if l.items.is_empty() => vec![(None, "Sentient Gateway".into(), sentient_installer_core::gateway::Status { legacy: l.legacy.clone(), legacy_image: l.legacy_image.clone(), ..Default::default() })],
            Some(l) => l.items.iter().map(|i| (Some(i.id()), i.name.clone(), i.status.clone())).collect(),
            None => Vec::new(),
        };
        let gateway_rows: Vec<Div> = gateways.iter().enumerate().filter_map(|(n, (id, name, s))| {
            let update = crate::manager::gateway::gateway_update(s, gateway_offer.as_ref(), cfg!(windows));
            let (sub, pill) = match &update {
                Some(u) => (u.about.clone(), None),
                None => crate::manager::gateway::gateway_summary(s, if checking && found.is_none() { None } else { gateway_checked.or(Some(false)) })?,
            };
            let mut row = ProductRow::new(update.as_ref().is_some_and(|u| u.why.is_none()), ui::Product::Gateway, name.clone(), sub);
            if let Some((tone, text)) = pill {
                row = row.pill(ui::pill(theme, tone, text));
            }
            if let Some(v) = s.version.clone() {
                let target = gateway_offer.as_ref().map(|o| o.version.clone()).filter(|t| sentient_installer_core::releases::is_newer(t, &v, false));
                row = row.button(crate::ui::button(("gateway-notes", n)).outline().label(t!("What's new")).on_click(move |_, _, cx| open_published_notes("Sentient Gateway", v.clone(), target.clone(), NotesOf::Gateway, cx)));
            }
            if s.installed {
                let can = self.gateway.as_ref().map(crate::manager::gateway::CanRun::of_list).unwrap_or_default();
                let all = found.as_ref().map(|f| f.gateway_versions.clone());
                let need = found.as_ref().and_then(|f| crate::manager::gateway::needed(&f.compatibility, &self.installed(), s.host.as_deref().unwrap_or_default()));
                let (me, again) = (cx.entity().downgrade(), cx.entity().downgrade());
                let id = id.clone();
                row = row.button(crate::manager::gateway::other_version(
                    &format!("gateway-other-{n}"),
                    name.clone(),
                    s.clone(),
                    all,
                    found.as_ref().and_then(|f| f.gateway.as_ref().err().cloned()),
                    need,
                    crate::manager::gateway::file_target(cfg!(windows), std::env::consts::ARCH, &can),
                    can,
                    gw_busy,
                    std::rc::Rc::new(move |o, cx: &mut App| {
                        me.update(cx, |p, cx| p.start_gateway_to(id.clone(), o, cx)).ok();
                    }),
                    std::rc::Rc::new(move |cx: &mut App| {
                        again.update(cx, |p, cx| p.updates.update(cx, |u, cx| u.check_now(cx))).ok();
                    }),
                ));
            }
            if let Some(u) = update {
                row = row.pill(ui::pill(theme, Tone::Warn, t!("Update available"))).primary(crate::manager::gateway::update_button(theme, if n == 0 { "gateway-update".to_string() } else { format!("gateway-update-{n}") }, &u, gw_busy, std::rc::Rc::new({
                    let (this, id) = (cx.entity().downgrade(), id.clone());
                    move |_, cx: &mut App| {
                        this.update(cx, |p, cx| p.start_gateway_update(id.clone(), cx)).ok();
                    }
                })));
            }
            let row = row.build(theme);
            Some(row)
        }).collect();
        let gateway_progress = {
            let j = self.gateway_job.read(cx);
            let failed = matches!(j.state(), JobState::Failed(_));
            (j.is_running() || failed || matches!(j.state(), JobState::Done(_))).then(|| {
                let version = self.gateway_to.clone();
                let title = match gateways.iter().find(|(id, ..)| gateways.len() > 1 && id.is_some() && *id == self.gateway_id) {
                    Some((_, name, _)) => t!("Updating {parts}", parts = format!("{name} · {version}")),
                    None => t!("Updating the Sentient Gateway to {version}", version = version),
                };
                let mut acts: Vec<AnyElement> = Vec::new();
                if !j.is_running() {
                    acts.push(crate::ui::button("gateway-close").outline().label(t!("Close")).on_click(cx.listener(|this, _, _, cx| this.gateway_job.update(cx, |job, cx| job.reset(cx)))).into_any_element());
                }
                if failed {
                    acts.push(crate::ui::button("gateway-retry").primary().label(t!("Try again")).on_click(cx.listener(|this, _, _, cx| this.start_gateway_update(this.gateway_id.clone(), cx))).into_any_element());
                }
                crate::manager::jobview::JobView::new("gw-update", title, &self.gateway_job).actions(acts).render(cx)
            })
        };

        // A5: a candidate the Stable channel leaves out.
        let hint = found.as_ref().and_then(|f| {
            match (&f.manager_candidate, &f.sentient_candidate) {
                (Some(m), Some(s)) => Some(t!(
                    "A release candidate, Platform Manager {manager} and SENTIENT {sentient}, is available on the \"Release candidate\" channel.",
                    manager = m,
                    sentient = s
                )),
                (Some(m), None) => Some(t!("A release candidate, Platform Manager {manager}, is available on the \"Release candidate\" channel.", manager = m)),
                (None, Some(s)) => Some(t!("A release candidate, SENTIENT {sentient}, is available on the \"Release candidate\" channel.", sentient = s)),
                (None, None) => None,
            }
        });

        ui::panel(theme)
            .child(
                h_flex()
                    .flex_wrap().justify_end()
                    .gap(crate::ui::button_gap())
                    .items_center()
                    .child(div().text_sm().child(t!("Channel")))
                    .child(channels)
                    .child(div().flex_1())
                    .child(
                        crate::ui::button("check-updates")
                            .outline()
                            .label(if checking { t!("Checking") } else { t!("Check for updates") })
                            .disabled(checking)
                            .on_click(cx.listener(|this, _, _, cx| this.updates.update(cx, |u, cx| u.check_now(cx)))),
                    ),
            )
            .when_some(stale, |p, n| p.child(div().text_size(px(13.)).text_color(theme.muted_foreground).child(n)))
            .when_some(unreachable, |p, e| {
                p.child(
                    h_flex()
                        .gap(crate::ui::button_gap())
                        .items_center()
                        .px_3()
                        .py_2()
                        .rounded(theme.radius)
                        .flex_wrap().justify_end()
                        .bg(theme.warning)
                        .text_color(theme.warning_foreground)
                        .child(div().flex_1().min_w(px(240.)).text_sm().child(if e.contains("limiting") {
                            t!("GitHub is limiting requests from this network. Try again in an hour.").to_string()
                        } else {
                            t!("The release page could not be reached. Nothing was changed.").to_string()
                        }))
                        .when(!e.contains("limiting"), |r| {
                            r.child(crate::ui::probed(crate::ui::button("retry-check").outline().label(t!("Try again")).on_click(cx.listener(|this, _, _, cx| this.updates.update(cx, |u, cx| u.check_now(cx))))))
                        })
                        .child(crate::ui::probed(crate::ui::button("from-file").outline().label(t!("Update from a file")).on_click(cx.listener(|this, _, _, cx| this.update_from_file(cx))))),
                )
            })
            .child(manager_row)
            .children(manager_progress)
            .children(sentient_row)
            .children(gateway_rows)
            .children(gateway_progress)
            .when_some(hint, |p, h| p.child(div().px_3().py_2().rounded(theme.radius).bg(theme.accent).text_sm().child(h)))
            .child(div().text_size(px(13.)).text_color(theme.muted_foreground).child(t!("{channel_note} Last checked: {when}.", channel_note = crate::i18n::tr_dyn(channel.about()), when = last)))
            .child(ui::panel(&theme).child(ui::switch_row(
                "daily-check",
                t!("Check for updates daily"),
                daily,
                false,
                None,
                cx.listener(|this, value: &bool, _, cx| {
                    let v = *value;
                    this.updates.update(cx, |u, cx| u.set_daily(v, cx));
                }),
            )))
    }

}

impl Render for UpdatePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(v) = self.debug_gate.take() {
            let me = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                me.update(cx, |p, cx| {
                    let go = p.runs(|_, _| {}, cx);
                    p.gated(v.clone(), licence_version::build_version(None, &v), go, window, cx);
                })
                .ok();
            });
        }
        let theme = cx.theme().clone();
        let page = ui::page(
            &theme,
            t!("Update"),
            t!("Install a newer SENTIENT, with its database changes, and go back automatically if it fails."),
        );
        let page = page.children(self.changes_panel(&theme, cx)).child(self.updates_panel(&theme, cx));
        if self.record.is_none() {
            return page.child(ui::not_installed(&theme));
        }
        // An update or roll back, in place of the rest (crate::manager::jobview).
        if let Some(title) = self.run_title.clone() {
            if !matches!(self.job.read(cx).state(), JobState::Idle) {
                let back = crate::manager::jobview::back_button("upd-run-back", t!("Update"), {
                    let me = cx.entity().downgrade();
                    move |_, cx| {
                        me.update(cx, |p, cx| {
                            p.run_title = None;
                            p.job.update(cx, |j, cx| j.reset(cx));
                            p.record = InstallationRecord::load();
                            p.refresh_rollback(cx);
                            cx.notify();
                        })
                        .ok();
                    }
                });
                let view = crate::manager::jobview::JobView::new("upd-run", title, &self.job).actions([back]).render(cx);
                return ui::page(&theme, t!("Update"), t!("Install a newer SENTIENT, with its database changes, and go back automatically if it fails.")).child(view);
            }
        }
        let busy = self.job.read(cx).is_running();
        page.child({
            let point = match &self.rollback {
                Some(Ok(Some(p))) => Some(p.clone()),
                _ => None,
            };
            let about: SharedString = match &self.rollback {
                None => t!("Looking for the version the last update replaced…").into(),
                Some(Err(_)) => "".into(),
                Some(Ok(None)) => t!("Nothing to roll back to: no update since the last roll back, or the last update did not keep the previous version.").into(),
                Some(Ok(Some(p))) => t!("Goes back to {version}.", version = p.describe()).into(),
            };
            ui::panel(&theme)
                .child(div().font_weight(FontWeight::MEDIUM).child(t!("Roll back last update")))
                .child(match &self.rollback {
                    Some(Err(e)) => ui::load_error(&theme, t!("The version before the last update could not be read."), e, crate::ui::button("rollback-retry").outline().label(t!("Try again")).on_click(cx.listener(|p, _, _, cx| p.refresh_rollback(cx)))),
                    _ => div().text_sm().child(about),
                })
                .when(point.is_some(), |panel| {
                    panel.child(ui::outcome(
                        &theme,
                        Tone::Warn,
                        t!("Everything written since that update is no longer in use after the roll back: SENTIENT goes back to the database copied just before it. The current database is kept aside until you remove it."),
                    ))
                })
                .children(
                    ui::card_actions(
                        &theme,
                        crate::ui::button("rollback")
                            .danger()
                            .label(t!("Roll back last update"))
                            .disabled(busy || point.is_none())
                            .on_click(cx.listener(|this, _, window, cx| this.confirm_rollback(window, cx))),
                    ),
                )
        })
        
    }
}

/// Going back to an older SENTIENT: what happens.
pub(crate) fn older_text(installed: &str, version: &str) -> String {
    t!(
        "SENTIENT {version} is older than {installed}, the version installed here. It is installed like an update: \
         the database is copied first, then {version} checks the database before anything changes. \
         If a newer version already changed the database ({installed} has database changes {version} does not know), \
         that check refuses and nothing is changed: {installed} keeps running. Going back is possible only between \
         versions with the same database.",
        version = version,
        installed = installed
    )
}

fn first_upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// What the update channel says about SENTIENT, for its product line.
pub(crate) enum Offered<'a> {
    Checking,
    NotChecked,
    UpToDate,
    Newer(&'a crate::updates::Offer),
}

/// The SENTIENT line's text and label: the same words for this computer and
/// for a remote server.
pub(crate) fn sentient_summary(installed: &str, state: Offered, manager_first: bool) -> (String, Option<(Tone, &'static str)>) {
    match state {
        Offered::Checking => (t!("{version} installed. Checking…", version = installed), None),
        Offered::NotChecked => (t!("{version} installed.", version = installed), Some((Tone::Neutral, t!("Not checked")))),
        Offered::UpToDate => (t!("{version} is up to date.", version = installed), Some((Tone::Good, t!("Up to date")))),
        Offered::Newer(o) if manager_first => (t!("{version} is available (installed {installed}). Update the Platform Manager first.", version = o.version, installed = installed), None),
        Offered::Newer(o) => (
            format!("{}{}", t!("{version} is available (installed {installed}).", version = o.version, installed = installed), if o.notes.is_empty() { String::new() } else { format!(" {}", o.notes) }),
            None,
        ),
    }
}

/// A product on the Update pages (this computer's and a server's): its
/// icon, name and state, what is known over the card's width, and its
/// buttons at the foot's right end, Update last.
pub(crate) struct ProductRow {
    logo: ui::Product,
    title: SharedString,
    highlight: bool,
    /// What is known, then quiet lines under it.
    lines: Vec<String>,
    pills: Vec<AnyElement>,
    buttons: Vec<AnyElement>,
    /// Update: after every other button.
    primary: Option<AnyElement>,
}

impl ProductRow {
    pub fn new(highlight: bool, logo: ui::Product, title: impl Into<SharedString>, about: String) -> Self {
        Self { logo, title: title.into(), highlight, lines: vec![about], pills: Vec::new(), buttons: Vec::new(), primary: None }
    }
    pub fn line(mut self, text: impl Into<String>) -> Self {
        self.lines.push(text.into());
        self
    }
    pub fn pill(mut self, pill: impl IntoElement) -> Self {
        self.pills.push(pill.into_any_element());
        self
    }
    pub fn button(mut self, b: impl IntoElement) -> Self {
        self.buttons.push(b.into_any_element());
        self
    }
    pub fn primary(mut self, b: impl IntoElement) -> Self {
        self.primary = Some(b.into_any_element());
        self
    }
    pub fn build(self, theme: &gpui_kit::component::Theme) -> Div {
        let Self { logo, title, highlight, lines, pills, mut buttons, primary } = self;
        buttons.extend(primary);
        ui::panel(theme)
            .gap_2()
            .when(highlight, |p| p.border_color(theme.primary))
            .child(h_flex().gap_2().flex_wrap().items_center().child(ui::product_logo(logo, 24.)).child(div().font_weight(FontWeight::MEDIUM).child(title)).children(pills))
            .children(lines.into_iter().filter(|l| !l.is_empty()).map(|l| ui::muted_line(theme, l, None)))
            .when(!buttons.is_empty(), |p| p.children(ui::card_buttons(theme, buttons)))
    }
}

/// "Other version": the published versions as a menu, the same for every
/// product, here and on a server. While the list is read the button turns;
/// a list that could not be read says why in its tooltip and is asked for
/// again with a click. `file`: the last entry, "Update from a file".
#[allow(clippy::too_many_arguments)]
pub(crate) fn version_menu(
    key: impl Into<SharedString>,
    id: SharedString,
    list: VersionList,
    busy: bool,
    pick: Rc<dyn Fn(String, &mut Window, &mut App)>,
    file: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    again: Rc<dyn Fn(&mut App)>,
) -> AnyElement {
    let button = crate::ui::button(id).outline().label(t!("Other version"));
    let items = match list {
        VersionList::Loading if file.is_none() => return button.loading(true).disabled(true).into_any_element(),
        VersionList::Failed(why) if file.is_none() => return button.icon(IconName::TriangleAlert).tooltip(why).on_click(move |_, _, cx| again(cx)).into_any_element(),
        VersionList::Got(v) => v,
        _ => Vec::new(),
    };
    if items.is_empty() && file.is_none() {
        return button.disabled(true).tooltip(t!("No other version is published.")).into_any_element();
    }
    crate::ui::fitted_dropdown(key, button.dropdown_caret(true).disabled(busy), move |menu, _, _| {
        let mut menu = menu;
        for (version, label, off) in &items {
            let (pick, v) = (pick.clone(), version.clone());
            menu = menu.item(PopupMenuItem::new(label.clone()).disabled(*off).on_click(move |_, window, cx| pick(v.clone(), window, cx)));
        }
        if let Some(file) = &file {
            let file = file.clone();
            if !items.is_empty() {
                menu = menu.separator();
            }
            menu = menu.item(PopupMenuItem::new(t!("Update from a file")).on_click(move |_, window, cx| file(window, cx)));
        }
        menu
    })
}

/// What [`version_menu`] lists.
pub(crate) enum VersionList {
    Loading,
    Failed(String),
    /// (version, label, off)
    Got(Vec<(String, String, bool)>),
}

/// The picked version before anything happens: from what to what, what it
/// does, whether the licence covers it, and the button that starts it.
pub(crate) struct VersionAsk {
    pub product: ui::Product,
    pub name: SharedString,
    pub from: String,
    pub to: String,
    pub about: String,
    /// The licence's word on it.
    pub pill: Option<(Tone, SharedString)>,
    /// Why it cannot run here: the button is off.
    pub why: Option<String>,
    /// "Accept breaking changes" is offered.
    pub breaking: bool,
    pub ok: SharedString,
    /// Gets "Accept breaking changes".
    pub go: Rc<dyn Fn(bool, &mut Window, &mut App)>,
}

pub(crate) fn open_version_dialog(ask: VersionAsk, cx: &mut App) {
    let title = format!("{}: {}", ask.name, t!("Other version"));
    let view = cx.new(|_| VersionDialog { ask, accept: false });
    let footer = cx.new(|_| VersionFooter { dialog: view.clone() });
    crate::modal::open(crate::modal::Modal { title: title.into(), body: view.into(), width: 560., icon: Some(Icon::new(IconName::RefreshCw)), on_close: None }, cx);
    crate::modal::set_footer(footer.into(), cx);
}

struct VersionDialog {
    ask: VersionAsk,
    accept: bool,
}

impl Render for VersionDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let a = &self.ask;
        v_flex()
            .gap_3()
            .child(ui::fact(&theme, t!("From"), a.from.clone()))
            .child(h_flex().gap_2().items_center().flex_wrap().child(ui::fact(&theme, t!("To"), a.to.clone())).children(a.pill.clone().map(|(tone, text)| ui::pill(&theme, tone, text))))
            .when(!a.about.is_empty(), |c| c.child(ui::muted_line(&theme, a.about.clone(), None)))
            .children(a.why.clone().map(|w| ui::outcome(&theme, Tone::Warn, w)))
            .when(a.breaking && a.why.is_none(), |c| {
                c.child(ui::switch_row("version-accept-breaking", t!("Accept breaking changes (only after reading what the update reports)"), self.accept, false, None, cx.listener(|d, v: &bool, _, cx| {
                    d.accept = *v;
                    cx.notify();
                })))
            })
    }
}

struct VersionFooter {
    dialog: Entity<VersionDialog>,
}

impl Render for VersionFooter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let d = self.dialog.read(cx);
        let (off, ok, go, dialog) = (d.ask.why.is_some(), d.ask.ok.clone(), d.ask.go.clone(), self.dialog.clone());
        ui::button_row(vec![
            crate::ui::button("version-cancel").outline().label(t!("Cancel")).on_click(|_, _, cx| crate::modal::close(cx)).into_any_element(),
            crate::ui::button("version-go")
                .primary()
                .label(ok)
                .disabled(off)
                .on_click(move |_, window, cx| {
                    let accept = dialog.read(cx).accept;
                    crate::modal::close(cx);
                    go(accept, window, cx);
                })
                .into_any_element(),
        ])
        .justify_end()
    }
}

/// "What's new" in a dialog: every version between the installed one and the
/// offered one. Nothing of it is printed on the page.
pub(crate) fn open_notes(product_name: &'static str, installed: &str, offer: &crate::updates::Offer, cx: &mut App) {
    let count = offer.between.len();
    let intro = if count > 1 { t!("You have {installed}. {count} versions are newer.", installed = installed, count = count) } else { t!("You have {installed}.", installed = installed) };
    let notes: Vec<crate::notes::Notes> = offer.between.clone();
    let fallback = offer.notes.clone();
    let view = cx.new(|_| NotesDialog { intro, notes, fallback });
    crate::modal::open(
        crate::modal::Modal { title: t!("What's new in {product} {version}", product = product_name, version = offer.version).into(), body: view.into(), width: 680., icon: Some(gpui_kit::component::Icon::empty().path("icons/file-text.svg")), on_close: None },
        cx,
    );
}

/// "What's new" on About with no newer Platform Manager offered: this
/// version's notes (and a few before it), from its built-in changelog, in
/// the same dialog. The page stays where it is.
pub(crate) fn open_own_notes(cx: &mut App) {
    let version = crate::updates::manager_version();
    let intro = t!("You have {installed}.", installed = version);
    let notes = crate::notes::recent_own(5);
    let view = cx.new(|_| NotesDialog { intro, notes, fallback: String::new() });
    crate::modal::open(
        crate::modal::Modal { title: t!("What's new in {product} {version}", product = "Platform Manager", version = version).into(), body: view.into(), width: 680., icon: Some(gpui_kit::component::Icon::empty().path("icons/file-text.svg")), on_close: None },
        cx,
    );
}

/// Whose published notes [`open_published_notes`] reads.
#[derive(Clone, Copy)]
pub(crate) enum NotesOf {
    Sentient,
    Gateway,
}

/// "What's new" for SENTIENT or the gateway from their releases on
/// sentient-release: with `target` (a newer version offered), every version
/// after `installed` up to it; without, `installed` and the four before it.
/// The release list is read in the background; the dialog says Checking
/// until it is there.
pub(crate) fn open_published_notes(product_name: &'static str, installed: String, target: Option<String>, of: NotesOf, cx: &mut App) {
    let version = target.clone().unwrap_or_else(|| installed.clone());
    let intro = t!("You have {installed}.", installed = installed);
    let view = cx.new(|cx: &mut Context<PublishedNotes>| {
        let task = cx.spawn(async move |this, cx| {
            let notes = cx
                .background_executor()
                .spawn(async move {
                    use sentient_installer_core::{gateway, releases};
                    let all = releases::list(releases::SENTIENT_REPO, false).map(|l| l.value).unwrap_or_default();
                    let belongs = move |r: &releases::Release| match of {
                        NotesOf::Sentient => releases::is_sentient(r),
                        NotesOf::Gateway => gateway::is_gateway(r),
                    };
                    let version_of = move |r: &releases::Release| match of {
                        NotesOf::Sentient => r.version(),
                        NotesOf::Gateway => gateway::version_of(r),
                    };
                    match &target {
                        Some(t) => crate::notes::between(&all, &installed, t, belongs, version_of),
                        None => crate::notes::recent(&all, &installed, 5, belongs, version_of),
                    }
                })
                .await;
            this.update(cx, |d: &mut PublishedNotes, cx| {
                d.notes = Some(notes);
                cx.notify();
            })
            .ok();
        });
        PublishedNotes { intro, notes: None, _task: task }
    });
    crate::modal::open(
        crate::modal::Modal { title: t!("What's new in {product} {version}", product = product_name, version = version).into(), body: view.into(), width: 680., icon: Some(gpui_kit::component::Icon::empty().path("icons/file-text.svg")), on_close: None },
        cx,
    );
}

struct PublishedNotes {
    intro: String,
    /// None while the release list is read.
    notes: Option<Vec<crate::notes::Notes>>,
    _task: Task<()>,
}

impl Render for PublishedNotes {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body = match &self.notes {
            None => div().text_sm().text_color(theme.muted_foreground).child(t!("Checking…")).into_any_element(),
            Some(n) if n.iter().any(|n| n.has_entries() || !n.summary.is_empty()) => ui::release_notes(&theme, n).into_any_element(),
            Some(_) => ui::outcome(&theme, Tone::Warn, t!("The release notes could not be loaded.").to_string()).into_any_element(),
        };
        v_flex().gap_3().child(div().text_sm().text_color(theme.muted_foreground).child(self.intro.clone())).child(body)
    }
}

struct NotesDialog {
    intro: String,
    notes: Vec<crate::notes::Notes>,
    /// The release's one-line summary, when its notes could not be read.
    fallback: String,
}

impl Render for NotesDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let loaded = self.notes.iter().any(|n| n.has_entries() || !n.summary.is_empty());
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(theme.muted_foreground).child(self.intro.clone()))
            .child(if loaded {
                ui::release_notes(&theme, &self.notes).into_any_element()
            } else {
                ui::outcome(
                    &theme,
                    Tone::Warn,
                    if self.fallback.is_empty() { t!("The release notes could not be loaded.").to_string() } else { t!("The release notes could not be loaded. Short summary: {summary}", summary = self.fallback) },
                )
                .into_any_element()
            })
    }
}

/// Beside an offer of a release without a signature: "Unsigned release"
/// while no signed release exists (it is used, with this warning), "Not
/// signed" once one does (the update refuses it). crate::signing has the rule.
fn signature_note(theme: &gpui_kit::component::Theme, o: &crate::updates::Offer, id: &'static str) -> Option<AnyElement> {
    if !o.unsigned {
        return None;
    }
    let (tone, text, help) = if o.signing_started {
        (Tone::Bad, t!("Not signed"), t!("This release has no signature while newer SENTIENT releases are signed, so it is not installed. Ask your supplier for a signed release."))
    } else {
        (Tone::Warn, t!("Unsigned release"), t!("Published before SENTIENT releases were signed. Its download is checked against its published checksum, not against the release signature. Releases from now on are signed, and an unsigned one is then refused."))
    };
    Some(
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .child(ui::pill(theme, tone, text))
            .child(ui::info(SharedString::from(format!("sig-{id}")), help.into()))
            .into_any_element(),
    )
}

/// "pulls quakestring/sentient:<version>", with its release date when known.
fn pulls(version: &str, date: &str) -> String {
    if date.is_empty() {
        t!("pulls quakestring/sentient:{version}", version = version)
    } else {
        t!("pulls quakestring/sentient:{version}, released {date}", version = version, date = date)
    }
}

/// How a native package is fetched, with its release date when known.
fn downloaded(date: &str) -> String {
    if date.is_empty() {
        t!("downloaded from the SENTIENT releases site and checked before use").to_string()
    } else {
        t!("downloaded from the SENTIENT releases site and checked before use; released {date}", date = date)
    }
}

/// The window's Platform Manager update job, for screens that show its
/// state (About's pill) without owning it.
pub struct SelfUpdateJob(pub Entity<Job>);

impl Global for SelfUpdateJob {}

/// Whether the Platform Manager is updating itself now.
pub fn self_updating(cx: &App) -> bool {
    cx.try_global::<SelfUpdateJob>().is_some_and(|j| j.0.read(cx).is_running())
}

/// The self-update's progress and log in a dialog (the notice's Details).
pub struct SelfUpdateDetails {
    job: Entity<Job>,
    _observe: Subscription,
}

impl SelfUpdateDetails {
    pub fn open(job: Entity<Job>, cx: &mut App) {
        let view = cx.new(|cx| {
            let _observe = cx.observe(&job, |_, _, cx| cx.notify());
            SelfUpdateDetails { job, _observe }
        });
        crate::modal::open(crate::modal::Modal { title: t!("Updating the Platform Manager").into(), body: view.into(), width: 760., icon: Some(gpui_kit::component::Icon::empty().path("icons/download.svg")), on_close: None }, cx);
    }
}

impl Render for SelfUpdateDetails {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::manager::jobview::JobView::new("self-update-details", t!("Updating the Platform Manager"), &self.job).render(cx)
    }
}

/// Start the Platform Manager's own update on `job` (the window's): its
/// steps, then the download and the switch to the new program, which quits
/// this one once it runs. Nothing when no update is offered or one runs.
pub fn start_manager_update(job: &Entity<Job>, offer: Option<crate::updates::Offer>, cx: &mut App) {
    let Some(offer) = offer else { return };
    if job.read(cx).is_running() {
        return;
    }
    let plan = crate::updates::SELF_UPDATE_STEPS.iter().map(|s| sentient_installer_core::progress::PlanStep::new(*s).weight(if *s == "Downloading" { 4. } else { 1. })).collect();
    job.update(cx, |job, _| {
        job.set_plan(plan);
        job.set_cancellable();
    });
    job.update(cx, |job, cx| job.start("Updating the Platform Manager", move |sink| crate::updates::install_manager(&offer, &sink).map(|_| ()), cx));
}
