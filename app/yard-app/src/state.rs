//! `AppState` (M6 design §7.1): the app's view of yardd, one `Resource` per list, kept fresh by
//! the refresh policy in yard-app-model and the update stream from the session.

use crate::daemon::{BoxFuture, Daemon, call};
use gpui::{App, AppContext, Context, Entity, Task};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::oneshot;
use yard_app_model::jobs::{JobKey, JobPhase, JobsStore};
use yard_app_model::refresh::{RefreshQueue, ResourceKey, invalidation};
use yard_app_model::transfers::TransferStore;
use yard_client::api;
use yard_client::session::{ConnectionState, Update};
use yard_proto::methods::DoctorParams;
use yard_proto::{
    CaInfo, DbInstanceList, DoctorReport, ExtInfo, NodeList, PhpInfo, PortInfo, ServiceInfo, ServiceState,
    ShareInfo, SiteDetail, SiteInfo, SourceInfo, StatusInfo, TunnelDomain, TunnelInfo, YardError,
};

/// The last value of a list, the last error fetching it, whether a fetch is in flight, and when it
/// last succeeded. A failed fetch keeps the value it had.
#[derive(Debug, Clone)]
pub struct Resource<T> {
    pub value: Option<T>,
    pub error: Option<YardError>,
    pub loading: bool,
    pub updated_at: Option<OffsetDateTime>,
}

impl<T> Default for Resource<T> {
    fn default() -> Self {
        Resource { value: None, error: None, loading: false, updated_at: None }
    }
}

impl<T: DeserializeOwned> Resource<T> {
    fn put(&mut self, answer: Result<Value, YardError>) {
        self.loading = false;
        let decoded = answer.and_then(|v| serde_json::from_value(v).map_err(YardError::internal));
        match decoded {
            Ok(v) => {
                self.value = Some(v);
                self.error = None;
                self.updated_at = Some(OffsetDateTime::now_utc());
            }
            Err(e) => self.error = Some(e),
        }
    }
}

pub struct AppState {
    daemon: Arc<dyn Daemon>,
    debounce: Duration,
    pub connection: ConnectionState,
    pub epoch: u64,
    pub status: Resource<StatusInfo>,
    pub sites: Resource<Vec<SiteInfo>>,
    pub services: Resource<Vec<ServiceInfo>>,
    pub php: Resource<Vec<PhpInfo>>,
    pub node: Resource<NodeList>,
    pub tunnels: Resource<Vec<TunnelInfo>>,
    pub tunnel_domains: Resource<Vec<TunnelDomain>>,
    /// `shares.list` (protocol 2.18): the sites on the tailnet.
    pub shares: Resource<Vec<ShareInfo>>,
    pub ports: Resource<Vec<PortInfo>>,
    pub sources: Resource<Vec<SourceInfo>>,
    pub ca: Resource<CaInfo>,
    /// `engines.list`: the Add picker's engines and the recipe errors (protocol 2.13); an older
    /// yardd answers it with an error, and the picker falls back to the fixed list.
    pub engines: Resource<yard_proto::EnginesListResult>,
    /// `runtimes.list`: every runtime and the recipes that did not load (protocol 2.17).
    pub runtimes: Resource<yard_proto::RuntimesList>,
    pub extensions: HashMap<String, Resource<Vec<ExtInfo>>>,
    pub site_detail: HashMap<String, Resource<SiteDetail>>,
    /// `db.list` per MySQL or PostgreSQL instance (db spec §10).
    pub databases: HashMap<String, Resource<Vec<DbInstanceList>>>,
    pub doctor: Resource<DoctorReport>,
    pub jobs: JobsStore,
    /// The dumps and imports this app runs through the CLI, shown in Activity.
    pub transfers: TransferStore,
    /// How to stop each running transfer (Cancel, and quitting).
    pub interrupts: HashMap<u64, Arc<crate::platform::cli::CliChild>>,
    /// Database lists asked for while their instance was not up (asleep, stopped, starting, or
    /// not listed yet): fetched once the services list says it runs, since listing wakes it.
    deferred: HashSet<ResourceKey>,
    /// The last `yard self-update --check` answer (M7 spec §6.3); none until one succeeds.
    pub update: Option<yard_app_model::update::Check>,
    queue: RefreshQueue,
    flush: Option<Task<()>>,
    waiters: Vec<(JobKey, oneshot::Sender<JobPhase>)>,
    _updates: Task<()>,
}

/// What the menu bar menu and its icon read. The menu is always on screen, so a connect fetches
/// these whether or not a window ever showed them (design §7.2). The PHP list brings each installed
/// version's extensions with it, for the Xdebug submenu (`store`).
const MENU: [ResourceKey; 6] = [
    ResourceKey::Status,
    ResourceKey::Sites,
    ResourceKey::Services,
    ResourceKey::Ports,
    ResourceKey::Tunnels,
    ResourceKey::Php,
];

impl AppState {
    /// Starts reading the daemon's updates; fetches are coalesced over `debounce`.
    pub fn new(daemon: Arc<dyn Daemon>, debounce: Duration, cx: &mut App) -> Entity<AppState> {
        cx.new(|cx| {
            let mut updates = daemon.take_updates();
            let reader = cx.spawn(async move |this, cx| {
                while let Some(update) = updates.recv().await {
                    if this.update(cx, |s: &mut AppState, cx| s.on_update(update, cx)).is_err() {
                        return;
                    }
                }
            });
            AppState {
                daemon,
                debounce,
                connection: ConnectionState::Connecting,
                epoch: 0,
                status: Resource::default(),
                sites: Resource::default(),
                services: Resource::default(),
                php: Resource::default(),
                node: Resource::default(),
                tunnels: Resource::default(),
                tunnel_domains: Resource::default(),
                shares: Resource::default(),
                ports: Resource::default(),
                sources: Resource::default(),
                ca: Resource::default(),
                runtimes: Resource::default(),
                engines: Resource::default(),
                extensions: HashMap::new(),
                site_detail: HashMap::new(),
                databases: HashMap::new(),
                doctor: Resource::default(),
                jobs: JobsStore::default(),
                transfers: TransferStore::default(),
                interrupts: HashMap::new(),
                deferred: HashSet::new(),
                update: None,
                queue: RefreshQueue::default(),
                flush: None,
                waiters: vec![],
                _updates: reader,
            }
        })
    }

    pub fn refresh(&mut self, keys: impl IntoIterator<Item = ResourceKey>, cx: &mut Context<Self>) {
        let keys: Vec<ResourceKey> = keys.into_iter().filter(|k| self.ready(k)).collect();
        self.queue.invalidate(keys);
        self.schedule(cx);
    }

    /// Whether `key` may be fetched now. Listing an instance's databases wakes it, so a list is
    /// fetched only while its instance runs; one asked for before that waits in `deferred`, and
    /// one for an engine without databases (or an instance that is gone) is never fetched.
    fn ready(&mut self, key: &ResourceKey) -> bool {
        let ResourceKey::Databases(name) = key else { return true };
        let instance = self.services.value.as_ref().map(|list| list.iter().find(|s| &s.name == name));
        match instance {
            Some(None) => {
                self.deferred.remove(key);
                false
            }
            Some(Some(s)) if !yard_app_model::db::has_databases(&s.engine) => false,
            Some(Some(s)) if s.state == ServiceState::Running => {
                self.deferred.remove(key);
                true
            }
            _ => {
                self.deferred.insert(key.clone());
                false
            }
        }
    }

    /// A `db.list` answer the app asked for itself (List databases, which wakes the instance).
    pub fn put_databases(&mut self, name: &str, lists: Vec<DbInstanceList>, cx: &mut Context<Self>) {
        let r = self.databases.entry(name.to_string()).or_default();
        r.put(Ok(json!(lists)));
        self.deferred.remove(&ResourceKey::Databases(name.to_string()));
        cx.notify();
    }

    /// Stops a running dump or import, as Ctrl-C would.
    pub fn interrupt(&mut self, id: u64) {
        if let Some(child) = self.interrupts.get(&id) {
            child.interrupt();
        }
    }

    /// Stops every running dump and import.
    pub fn interrupt_all(&self) {
        self.interrupts.values().for_each(|child| child.interrupt());
    }

    /// The window or menu became active: `status`, and what is on screen.
    pub fn became_active(&mut self, visible: &[ResourceKey], cx: &mut Context<Self>) {
        self.refresh(std::iter::once(ResourceKey::Status).chain(visible.iter().cloned()), cx);
    }

    /// `doctor` is slow and runs brew, so it is fetched only when asked.
    pub fn run_doctor(&mut self, cx: &mut Context<Self>) {
        self.doctor.loading = true;
        let daemon = self.daemon.clone();
        cx.spawn(async move |this, cx| {
            let answer = call(&*daemon, api::DOCTOR, DoctorParams::default()).await.map(|r| json!(r));
            let _ = this.update(cx, |s, cx| {
                s.doctor.put(answer);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// A port list yardd answered to something other than `ports.list` (`ports.check`).
    pub fn set_ports(&mut self, ports: Vec<yard_proto::PortInfo>) {
        self.ports.value = Some(ports);
        self.ports.error = None;
        self.ports.updated_at = Some(OffsetDateTime::now_utc());
    }

    /// Records a job this app started, so its events and the answer make one record.
    pub fn claim(&mut self, job_id: &str, title: String) -> JobKey {
        let now = OffsetDateTime::now_utc();
        self.jobs.claim(job_id, self.epoch, title, now);
        // Its answer came after the connection dropped: its end will never arrive either.
        if !matches!(self.connection, ConnectionState::Connected(_)) {
            self.jobs.epoch_changed(self.epoch + 1, now);
        }
        JobKey { epoch: self.epoch, id: job_id.to_string() }
    }

    /// Resolves with the job's end, at once if it has already ended.
    pub fn wait_job(&mut self, key: JobKey) -> oneshot::Receiver<JobPhase> {
        let (tx, rx) = oneshot::channel();
        match self.jobs.phase(&key) {
            Some(p) if p.is_finished() => {
                let _ = tx.send(p.clone());
            }
            _ => self.waiters.push((key, tx)),
        }
        rx
    }

    fn on_update(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::State(state) => {
                if let ConnectionState::Connected(info) = &state {
                    if info.epoch != self.epoch {
                        self.epoch = info.epoch;
                        self.jobs.epoch_changed(info.epoch, OffsetDateTime::now_utc());
                        self.resolve_waiters();
                    }
                    let mut keys = self.queue.loaded();
                    keys.extend(MENU.iter().cloned());
                    self.refresh(keys, cx);
                }
                // The connection a job ran on dropped: its end will never arrive on it, so it is
                // Lost now rather than when (or if) yardd comes back.
                if matches!(self.connection, ConnectionState::Connected(_))
                    && matches!(state, ConnectionState::Disconnected(_) | ConnectionState::Incompatible(_))
                {
                    self.jobs.epoch_changed(self.epoch + 1, OffsetDateTime::now_utc());
                    self.resolve_waiters();
                }
                self.connection = state;
            }
            Update::Event(event) => {
                self.jobs.apply(&event, self.epoch, OffsetDateTime::now_utc());
                self.resolve_waiters();
                let services: HashSet<String> =
                    self.services.value.iter().flatten().map(|s| s.name.clone()).collect();
                let i = invalidation::keys(&event, &services);
                if let Some((unit, state)) = i.patch_unit
                    && let Some(u) =
                        self.status.value.as_mut().and_then(|s| s.units.iter_mut().find(|u| u.name == unit))
                {
                    u.state = state;
                }
                if let Some(t) = i.upsert_tunnel
                    && let Some(list) = self.tunnels.value.as_mut()
                {
                    match list.iter_mut().find(|x| x.site == t.site) {
                        Some(x) => *x = t,
                        None => list.push(t),
                    }
                }
                if let Some(share) = i.upsert_share
                    && let Some(list) = self.shares.value.as_mut()
                {
                    match list.iter_mut().find(|x| x.site == share.site) {
                        Some(x) => *x = share,
                        None => list.push(share),
                    }
                }
                let mut keys = i.keys;
                if i.all_extensions {
                    keys.extend(self.extensions.keys().map(|v| ResourceKey::Extensions(v.clone())));
                }
                if i.all_site_details {
                    keys.extend(self.site_detail.keys().map(|n| ResourceKey::SiteDetail(n.clone())));
                }
                if !keys.is_empty() {
                    self.refresh(keys, cx);
                }
            }
        }
        cx.notify();
    }

    fn resolve_waiters(&mut self) {
        let jobs = &self.jobs;
        let waiters = std::mem::take(&mut self.waiters);
        for (key, tx) in waiters {
            match jobs.phase(&key) {
                Some(p) if p.is_finished() => {
                    let _ = tx.send(p.clone());
                }
                _ => self.waiters.push((key, tx)),
            }
        }
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.flush.is_some() {
            return;
        }
        let wait = self.debounce;
        self.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |s, cx| {
                s.flush = None;
                s.fetch_due(cx);
            });
        }));
    }

    fn fetch_due(&mut self, cx: &mut Context<Self>) {
        for key in self.queue.due() {
            self.queue.started(key.clone());
            let fetch = self.fetch(&key);
            cx.spawn(async move |this, cx| {
                let answer = fetch.await;
                let _ = this.update(cx, |s, cx| {
                    s.store(&key, answer);
                    if key == ResourceKey::Php {
                        let unseen = s.unseen_extensions();
                        if !unseen.is_empty() {
                            s.refresh(unseen, cx);
                        }
                    }
                    if key == ResourceKey::Services && !s.deferred.is_empty() {
                        let waiting: Vec<ResourceKey> = s.deferred.iter().cloned().collect();
                        s.refresh(waiting, cx);
                    }
                    if s.queue.finished(key) {
                        s.schedule(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The extension lists of installed PHP versions never asked for. Once asked, a list is
    /// refetched by the events that change it and on reconnect, never by drawing a screen.
    fn unseen_extensions(&self) -> Vec<ResourceKey> {
        let installed = self.php.value.iter().flatten().filter(|p| p.installed);
        installed
            .filter(|p| !self.extensions.contains_key(&p.version))
            .map(|p| ResourceKey::Extensions(p.version.clone()))
            .collect()
    }

    fn fetch(&mut self, key: &ResourceKey) -> BoxFuture<'static, Result<Value, YardError>> {
        let (name, params) = match key {
            ResourceKey::Status => (api::STATUS.name, Value::Null),
            ResourceKey::Sites => (api::SITES_LIST.name, Value::Null),
            ResourceKey::Services => (api::SERVICES_LIST.name, Value::Null),
            ResourceKey::Php => (api::PHP_LIST.name, json!({"available": true})),
            ResourceKey::Node => (api::NODE_LIST.name, Value::Null),
            ResourceKey::Tunnels => (api::TUNNELS_LIST.name, Value::Null),
            ResourceKey::TunnelDomains => (api::TUNNELS_DOMAINS.name, Value::Null),
            ResourceKey::Shares => (api::SHARES_LIST.name, Value::Null),
            ResourceKey::Ports => (api::PORTS_LIST.name, Value::Null),
            ResourceKey::Sources => (api::SOURCES_LIST.name, Value::Null),
            ResourceKey::Ca => (api::CA_INFO.name, Value::Null),
            ResourceKey::Engines => (api::ENGINES_LIST.name, Value::Null),
            ResourceKey::Runtimes => (api::RUNTIMES_LIST.name, Value::Null),
            ResourceKey::Extensions(v) => {
                self.extensions.entry(v.clone()).or_default().loading = true;
                (api::EXT_LIST.name, json!({"php": v}))
            }
            ResourceKey::SiteDetail(n) => {
                self.site_detail.entry(n.clone()).or_default().loading = true;
                (api::SITES_INFO.name, json!({"site": n}))
            }
            ResourceKey::Databases(n) => {
                self.databases.entry(n.clone()).or_default().loading = true;
                return self.daemon.call_value(api::DB_LIST.name, api::DB_LIST.slow, json!({"service": n}));
            }
        };
        self.daemon.call_value(name, false, params)
    }

    fn store(&mut self, key: &ResourceKey, answer: Result<Value, YardError>) {
        match key {
            ResourceKey::Status => self.status.put(answer),
            ResourceKey::Sites => self.sites.put(answer),
            ResourceKey::Services => self.services.put(answer),
            ResourceKey::Php => self.php.put(answer),
            ResourceKey::Node => self.node.put(answer),
            ResourceKey::Tunnels => self.tunnels.put(answer),
            ResourceKey::TunnelDomains => self.tunnel_domains.put(answer),
            ResourceKey::Shares => self.shares.put(answer),
            ResourceKey::Ports => self.ports.put(answer),
            ResourceKey::Sources => self.sources.put(answer),
            ResourceKey::Ca => self.ca.put(answer),
            ResourceKey::Engines => self.engines.put(answer),
            ResourceKey::Runtimes => self.runtimes.put(answer),
            ResourceKey::Extensions(v) => self.extensions.entry(v.clone()).or_default().put(answer),
            ResourceKey::SiteDetail(n) => self.site_detail.entry(n.clone()).or_default().put(answer),
            ResourceKey::Databases(n) => self.databases.entry(n.clone()).or_default().put(answer),
        }
        self.prune(key);
    }

    /// Drops the details of sites and PHP versions a fresh list no longer names, so events stop
    /// refetching them.
    fn prune(&mut self, key: &ResourceKey) {
        match key {
            ResourceKey::Sites if self.sites.error.is_none() => {
                let Some(sites) = &self.sites.value else { return };
                self.site_detail.retain(|n, _| sites.iter().any(|s| &s.name == n));
            }
            ResourceKey::Php if self.php.error.is_none() => {
                let Some(php) = &self.php.value else { return };
                self.extensions.retain(|v, _| php.iter().any(|p| p.installed && &p.version == v));
            }
            ResourceKey::Services if self.services.error.is_none() => {
                let Some(services) = &self.services.value else { return };
                self.databases.retain(|n, _| services.iter().any(|s| &s.name == n));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeDaemon, connected, site, status};
    use gpui::TestAppContext;
    use serde_json::json;
    use std::time::Duration;
    use yard_app_model::refresh::ResourceKey;
    use yard_proto::{ErrorCode, Event, YardError};

    const DEBOUNCE: Duration = Duration::from_millis(50);

    fn settle(cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(DEBOUNCE * 2);
        cx.run_until_parked();
    }

    fn started(cx: &mut TestAppContext, fake: &Arc<FakeDaemon>) -> Entity<AppState> {
        fake.answer("status", status());
        fake.answer("sites.list", json!([site("blog", json!([]))]));
        let state = cx.update(|cx| AppState::new(fake.clone(), DEBOUNCE, cx));
        fake.push(connected(1));
        settle(cx);
        state
    }

    /// An unlinked site's detail and an uninstalled PHP's extensions are dropped with the lists
    /// that no longer name them, so no event asks yardd for them again (M6 final review: each
    /// reconcile asked sites.info for every site ever opened, and the gone ones failed).
    #[gpui::test]
    async fn details_of_what_is_gone_are_dropped(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        let state = started(cx, &fake);
        fake.answer(
            "php.list",
            json!([
                {"version": "8.4", "default": true, "installed": true, "sites": [], "pool": "running"},
                {"version": "7.1", "default": false, "installed": false, "sites": [], "pool": null}
            ]),
        );
        fake.answer("ext.list", json!([]));
        state.update(cx, |s, cx| {
            s.site_detail.entry("gone".into()).or_default();
            s.site_detail.entry("blog".into()).or_default();
            s.extensions.entry("7.1".into()).or_default();
            s.refresh(vec![ResourceKey::Sites, ResourceKey::Php], cx);
        });
        settle(cx);
        state.read_with(cx, |s, _| {
            assert!(!s.site_detail.contains_key("gone") && s.site_detail.contains_key("blog"));
            assert!(!s.extensions.contains_key("7.1") && s.extensions.contains_key("8.4"));
        });
    }

    /// The menu bar menu is always on screen: a connect fetches what it and the icon read (sites,
    /// services, ports, tunnels) with `status`, and a new epoch also what a window loaded. Found by
    /// the checklist script: a launch with no window open left the menu without sites or services
    /// until the next event.
    #[gpui::test]
    async fn connect_fetches_what_the_menu_shows_and_loaded_resources(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        let state = started(cx, &fake);
        let menu = |fake: &FakeDaemon| {
            ["status", "sites.list", "services.list", "ports.list", "tunnels.list", "php.list"]
                .map(|m| fake.count(m))
        };
        assert_eq!(menu(&fake), [1; 6], "the menu's resources on the first connect");
        assert_eq!(fake.count("node.list"), 0, "nothing the menu does not show");
        assert!(state.read_with(cx, |s, _| s.status.value.is_some() && s.sites.value.is_some()));
        state.update(cx, |s, cx| s.refresh([ResourceKey::Node], cx));
        settle(cx);
        fake.push(connected(2));
        settle(cx);
        assert_eq!(menu(&fake), [2; 6]);
        assert_eq!(fake.count("node.list"), 2, "a new epoch fetches what was loaded");
    }

    /// The menu's Xdebug submenu reads each installed PHP's extensions, so a connect fetches the
    /// PHP list and then those (M6 final review: the submenu was missing after a launch until the
    /// PHP screen had shown that version).
    #[gpui::test]
    async fn connect_fetches_each_installed_phps_extensions(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        fake.answer(
            "php.list",
            json!([
                {"version": "7.1", "default": false, "installed": true, "sites": [], "pool": null},
                {"version": "8.3", "default": false, "installed": false, "sites": [], "pool": null},
                {"version": "8.4", "default": true, "installed": true, "sites": [], "pool": "running"}
            ]),
        );
        fake.answer("ext.list", json!([{"name": "xdebug", "source": "pecl", "enabled": true}]));
        let state = started(cx, &fake);
        settle(cx);
        let mut asked: Vec<String> =
            fake.calls().into_iter().filter(|(m, _)| m == "ext.list").map(|(_, p)| p.to_string()).collect();
        asked.sort();
        assert_eq!(asked, [r#"{"php":"7.1"}"#, r#"{"php":"8.4"}"#]);
        assert!(state.read_with(cx, |s, _| s.extensions.get("8.4").is_some_and(|r| r.value.is_some())));
    }

    #[gpui::test]
    async fn reconciled_refetches_once_after_debounce(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        let state = started(cx, &fake);
        for _ in 0..3 {
            fake.event(Event::Reconciled { config_error: None });
        }
        cx.run_until_parked();
        assert_eq!(fake.count("sites.list"), 1, "nothing more before the debounce");
        settle(cx);
        assert_eq!(fake.count("sites.list"), 2);
        assert_eq!(state.read_with(cx, |s, _| s.sites.value.as_ref().map(Vec::len)), Some(1));
    }

    #[gpui::test]
    async fn a_failed_fetch_keeps_the_last_value(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        let state = started(cx, &fake);
        state.update(cx, |s, cx| s.refresh([ResourceKey::Sites], cx));
        settle(cx);
        fake.fail("sites.list", YardError::new(ErrorCode::Internal, "lost"));
        state.update(cx, |s, cx| s.refresh([ResourceKey::Sites], cx));
        settle(cx);
        state.read_with(cx, |s, _| {
            assert_eq!(s.sites.value.as_ref().map(Vec::len), Some(1));
            assert_eq!(s.sites.error.as_ref().map(|e| e.message.as_str()), Some("lost"));
        });
    }

    #[gpui::test]
    async fn doctor_runs_only_when_asked(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        fake.answer("doctor", json!({"checks": []}));
        let state = started(cx, &fake);
        fake.event(Event::Reconciled { config_error: None });
        settle(cx);
        assert_eq!(fake.count("doctor"), 0);
        state.update(cx, |s, cx| s.run_doctor(cx));
        settle(cx);
        assert_eq!(fake.count("doctor"), 1);
        assert!(state.read_with(cx, |s, _| s.doctor.value.is_some()));
    }

    #[gpui::test]
    async fn became_active_refetches_the_visible_lists(cx: &mut TestAppContext) {
        let fake = FakeDaemon::new();
        let state = started(cx, &fake);
        state.update(cx, |s, cx| s.became_active(&[ResourceKey::Sites], cx));
        settle(cx);
        assert_eq!((fake.count("status"), fake.count("sites.list")), (2, 2));
    }
}
