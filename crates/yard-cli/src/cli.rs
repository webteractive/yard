//! Command-line surface of `yard`. Parsing only; commands live in `commands/`.

use clap::{Parser, Subcommand};
use std::ffi::OsString;
use std::path::PathBuf;

/// `0.1.0 (abc1234, 2026-10-19)` — the first line of every version report.
pub const LONG_VERSION: &str =
    concat!(env!("CARGO_PKG_VERSION"), " (", env!("YARD_BUILD_COMMIT"), ", ", env!("YARD_BUILD_DATE"), ")");

#[derive(Debug, Parser)]
#[command(
    name = "yard",
    about = "Local PHP development environment for macOS",
    after_help = "Engines:\n  yard <engine> [verb] uses a service instance: yard mysql, yard postgres (or pgsql), yard redis,\n  and every engine yard engines lists. Verbs: shell (the default), list, create, dump, import,\n  connect, open; an engine has the ones it supports.\n\nFor agents and scripts: every command accepts --json.",
    // `yard <engine>` arrives as an external subcommand (recipes spec §9.1).
    allow_external_subcommands = true,
    // `--version` also asks yardd and the helper, so it is ours rather than clap's.
    disable_version_flag = true
)]
pub struct Cli {
    /// Print machine-readable JSON instead of human output.
    #[arg(long, global = true)]
    pub json: bool,

    /// Use this data root instead of YARD_ROOT or ~/.yard.
    #[arg(long, global = true, value_name = "PATH")]
    pub root: Option<PathBuf>,

    /// Print the CLI, daemon, helper and protocol versions.
    #[arg(short = 'V', long)]
    pub version: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Install yardd's LaunchAgent and start it (refused while the agent serves another data root).
    /// Installs nginx and dnsmasq from Homebrew first when they are missing, after asking.
    Start {
        /// Install a missing nginx or dnsmasq without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Stop yardd and unload its LaunchAgent; sites stop being served (refused for another root's agent).
    Stop,
    /// Show the profile, TLD, units and site count.
    Status,
    /// Show the CLI, daemon, helper and protocol versions.
    Version,
    /// Take Yard off this Mac: yardd, the CA's trust, the helper, ~/.yard (unless --keep-data),
    /// the app's settings and Yard.app. Homebrew and what it installed stay.
    Uninstall {
        /// Keep ~/.yard (sites, service data, the CA) for a reinstall.
        #[arg(long)]
        keep_data: bool,
        /// Uninstall without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Replace Yard.app, the CLI and yardd with the latest release (Homebrew installs: brew upgrade).
    SelfUpdate {
        /// Only say whether a newer release exists.
        #[arg(long)]
        check: bool,
        /// Update without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Check the installation and print the command that fixes each problem.
    Doctor,
    /// List the sites Yard serves.
    Sites,
    /// Serve the current directory as NAME.<tld>.
    Link {
        /// The site name; defaults to the current directory's name.
        name: Option<String>,
        /// Install what the project's .yard needs, and the Node it pins, without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Write the current project's .yard (kept in Yard's data root unless --local), link
    /// it, and install what it needs after asking.
    Init {
        /// The site name when the project is not linked yet; defaults to the directory's name.
        name: Option<String>,
        /// Rewrite the settings Yard detects in an existing .yard, keeping the rest.
        #[arg(long)]
        force: bool,
        /// Move a site with this name here even though this directory has its own .yard, the
        /// name's managed .yard is another directory's (kept as .yard-backup), or the name is a
        /// proxy. Without a .yard here, init moves it without asking.
        #[arg(long)]
        replace: bool,
        /// Install what the .yard needs, and the Node the project pins, without asking.
        #[arg(long)]
        yes: bool,
        /// Write .yard into the project instead of Yard's data root (sites/<name>/.yard).
        #[arg(long)]
        local: bool,
    },
    /// Stop serving a linked site.
    Unlink {
        /// The site name; defaults to the current directory's name.
        name: Option<String>,
    },
    /// Serve NAME.<tld> by proxying to URL, e.g. http://127.0.0.1:3000.
    Proxy { name: String, url: String },
    /// Stop serving a proxied site.
    Unproxy { name: String },
    /// Set the directory a site serves, relative to the site's path.
    Docroot {
        /// The docroot, e.g. public or web.
        path: String,
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
    /// Run a site on its own PHP version instead of the default.
    Isolate {
        /// The PHP build, e.g. 7.1, 8.4-zts or 8.4-<label>; it must be installed (yard php install).
        version: String,
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
    /// Run a site on the default PHP version again.
    Unisolate {
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
    /// Serve a site over HTTPS, with a certificate from Yard's local CA.
    Secure {
        /// The site; defaults to the site that contains the current directory.
        site: Option<String>,
    },
    /// Serve a site over plain HTTP again.
    Unsecure {
        /// The site; defaults to the site that contains the current directory.
        site: Option<String>,
    },
    /// Trust Yard's CA in your login keychain, so browsers accept its certificates.
    ///
    /// Runs macOS's security add-trusted-cert as you; macOS asks for your password.
    Trust,
    /// Remove Yard's CA from your login keychain.
    Untrust,
    /// List the registered ports, or change one.
    Ports {
        #[command(subcommand)]
        action: Option<PortsAction>,
    },
    /// List the PHP builds installed (brew's, its zts and debug variants, and your own), or
    /// install, remove or choose one.
    Php {
        #[command(subcommand)]
        action: Option<PhpAction>,
    },
    /// Node versions: list, install, remove, choose the default, or set a site's.
    Node {
        #[command(subcommand)]
        action: Option<NodeAction>,
    },
    /// List every runtime (PHP, Node, Composer and your own, from ~/.yard/runtimes/<key>.toml)
    /// with its shims, installed versions and default, and any recipe that did not load.
    Runtimes {
        #[command(subcommand)]
        action: Option<RuntimesAction>,
    },
    /// A runtime's versions: list, install, remove, choose the default, or set a site's.
    /// For php and node this is the same as yard php and yard node; Composer is per project,
    /// from getcomposer.org.
    Runtime {
        #[command(subcommand)]
        action: RuntimeAction,
    },
    /// PHP extensions: list, add, enable, disable and remove them.
    Ext {
        #[command(subcommand)]
        action: ExtAction,
    },
    /// Turn Xdebug on or off for a PHP version (add it first with yard ext add xdebug).
    Xdebug {
        state: OnOff,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Print the PATH line that puts Yard's php, composer, pecl, node, npm and npx shims
    /// first, for your shell profile; warns when another php or node (Herd's, nvm's, …)
    /// would still win. Edits nothing.
    InstallShims,
    /// List the service instances (MySQL, PostgreSQL, Redis, MinIO, emailulator), their ports,
    /// logins and who runs them.
    ///
    /// Instances sleep after 15 minutes unused unless set otherwise (service_sleep_after in yard.toml, or yard service sleep-after; off keeps one awake); a sleeping one wakes on the next PHP request, php or composer in a site that uses it, or yard service start. GUI clients cannot wake one.
    Services,
    /// Add, remove, start, stop or inspect one service instance.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Print the .env lines for a project's services (or one instance). Writes no file.
    ///
    /// In a linked project, or with --site, it prints the services the project's .yard
    /// lists. Outside a project, with no flag, it prints every instance.
    Env {
        /// The site; defaults to the linked project that contains the current directory.
        #[arg(long)]
        site: Option<String>,
        /// Print only this instance, e.g. mysql-8.4 (see yard services).
        #[arg(long)]
        service: Option<String>,
    },
    /// Show what a site runs on: PHP, docroot, HTTPS, extensions, services and unmet needs.
    Info {
        /// The site; defaults to the linked project that contains the current directory.
        site: Option<String>,
    },
    /// List the service engines: MySQL, PostgreSQL and MinIO, the recipes Yard carries, and your
    /// own in ~/.yard/engines, with where each program comes from and whether it is installed.
    Engines {
        #[command(subcommand)]
        action: Option<EnginesAction>,
    },
    /// List the brew taps Yard installs from, and what brew trusts in them.
    Sources,
    /// Change what brew trusts from Yard's taps.
    Source {
        #[command(subcommand)]
        action: SourceAction,
    },
    /// Put a site on the internet at a public URL through a cloudflared tunnel. --quick gives a
    /// random trycloudflare.com URL that lasts until yardd stops; --host gives a name on a domain
    /// you set up with yard tunnels domain add, which stays until yard untunnel. With neither, it
    /// asks when a domain is set up, and makes a quick tunnel when none is. Anyone with the URL
    /// reaches the site.
    Tunnel {
        /// The site; defaults to the site that contains the current directory.
        site: Option<String>,
        /// A random trycloudflare.com URL, until yardd stops.
        #[arg(long, conflicts_with = "host")]
        quick: bool,
        /// The public name, under a domain set up with yard tunnels domain add.
        #[arg(long, value_name = "HOSTNAME")]
        host: Option<String>,
        /// The tunnel provider; cloudflared is the only one.
        #[arg(long, value_name = "NAME")]
        provider: Option<String>,
        /// An existing Cloudflare tunnel to use instead of creating yard-<site>; it is never deleted.
        #[arg(long, value_name = "NAME|UUID", requires = "host")]
        tunnel: Option<String>,
        /// Replace a DNS record the host already has.
        #[arg(long, requires = "host")]
        overwrite_dns: bool,
    },
    /// Take a site off the internet. For a named tunnel, also deletes the Cloudflare tunnel Yard
    /// created; the DNS record is left for you to delete.
    Untunnel {
        /// The site; defaults to the site that contains the current directory.
        site: Option<String>,
        /// Keep the Cloudflare tunnel Yard created.
        #[arg(long)]
        keep_tunnel: bool,
    },
    /// List the sites on the internet through tunnels, with their public URLs and state.
    Tunnels {
        #[command(subcommand)]
        command: Option<TunnelsCommand>,
    },
    /// Open a site from your other devices over your tailnet, private and never on the internet,
    /// at https://<device>.<tailnet>.ts.net with a real certificate, so passkeys and Secure
    /// cookies work. The site becomes its own tailnet device, named <adjective>-<animal>-<hash>;
    /// --name replaces the two words. Anyone your tailnet's access rules allow reaches it: other
    /// users on the tailnet, shared-in devices, and anything else of yours on it. The first time
    /// it prints a sign-in link and opens it, and waits up to 10 minutes. The device's name goes
    /// into the public certificate logs (crt.sh); the site does not.
    Share {
        /// The site; defaults to the site that contains the current directory.
        site: Option<String>,
        /// The device name's first part, instead of two random words: lowercase letters, digits
        /// and -, up to 56 characters. Used when the device is made; it will be public in the
        /// certificate logs.
        #[arg(long, value_name = "PREFIX")]
        name: Option<String>,
    },
    /// Stop sharing a site on your tailnet: signs its device out and forgets its name and key, so
    /// the next yard share makes a new device. --keep-device keeps it signed in, named and stopped.
    Unshare {
        /// The site; defaults to the site that contains the current directory.
        site: Option<String>,
        /// Keep the device signed in and its name, so yard share starts it again without a sign-in.
        #[arg(long)]
        keep_device: bool,
    },
    /// List the sites shared on your tailnet: URL, state, device and when its key expires.
    Shares,
    /// Restart a unit: nginx, dnsmasq, php-fpm-<version>, tunnel-<site> or share-<site>.
    Restart { unit: String },
    /// Install or remove the root helper; run with sudo.
    Helper {
        #[command(subcommand)]
        action: HelperAction,
    },
    /// `yard <engine> [verb] …`: a service engine's own command (recipes spec §9.1).
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// Add a service: install its formula with brew if needed, give it a port, initialize
    /// its data, start it and print its .env lines. Shows brew's output; Ctrl-C cancels
    /// and undoes what the add created.
    ///
    /// Yard never installs emailulator itself: get it with its installer (curl -fsSL
    /// https://raw.githubusercontent.com/webteractive/emailulator/main/install.sh | sh). Then
    /// yard service add emailulator sets up its LaunchAgent (emailulator service install; --port
    /// is its SMTP port) unless one already catches mail, and points Yard at it. Its LaunchAgent
    /// runs it, so yard service start, stop, restart, port and remove refuse it; with no agent
    /// installed, remove forgets it.
    Add {
        /// Any engine yard engines lists (mysql, postgres, minio, redis, valkey, memcached,
        /// meilisearch, typesense, your own recipes), or emailulator.
        engine: String,
        /// The release line, e.g. 8.4 for MySQL or 17 for PostgreSQL; the engine's default
        /// when omitted. Every other engine has none.
        #[arg(long)]
        version: Option<String>,
        /// The port to pin; defaults to the engine's usual port, else the next free one.
        #[arg(long)]
        port: Option<u16>,
        /// Accepted for scripts. Adding asks nothing but the trust question, which --yes
        /// never answers: trust is granted only by yard source trust or by answering it.
        #[arg(long)]
        yes: bool,
    },
    /// Remove an instance and its data (or keep the data), after asking.
    ///
    /// Refused while a linked site's .yard lists the instance. Never runs brew uninstall.
    Remove {
        instance: String,
        /// Keep services/<instance>/data in place; everything else in the directory goes.
        #[arg(long)]
        keep_data: bool,
        /// Skip the question; required when there is no terminal.
        #[arg(long)]
        yes: bool,
    },
    /// Start an instance (and keep it started across yardd restarts), then wait until it is up.
    ///
    /// Instances sleep after 15 minutes unused unless set otherwise (service_sleep_after in yard.toml, or yard service sleep-after; off keeps one awake); a sleeping one wakes on the next PHP request, php or composer in a site that uses it, or yard service start. GUI clients cannot wake one.
    Start { instance: String },
    /// Stop an instance; yardd leaves it stopped until yard service start.
    Stop { instance: String },
    /// Restart a running instance, then wait until it is up.
    Restart { instance: String },
    /// Print the end of an instance's log (100 lines), and with -f keep following it.
    Logs {
        instance: String,
        /// Keep printing new lines until Ctrl-C.
        #[arg(short, long)]
        follow: bool,
        /// How many lines of the tail to print (at most 10000).
        #[arg(short = 'n', long, value_name = "N")]
        lines: Option<usize>,
    },
    /// Move an instance to another port (a running instance restarts on it).
    Port { instance: String, port: u16 },
    /// Set how long an instance may go unused before it sleeps, in services.toml.
    ///
    /// Instances sleep after 15 minutes unused unless set otherwise (service_sleep_after in yard.toml, or yard service sleep-after; off keeps one awake); a sleeping one wakes on the next PHP request, php or composer in a site that uses it, or yard service start. GUI clients cannot wake one.
    SleepAfter {
        instance: String,
        /// A duration of at least 60s (90s, 15m, 1h), off to keep it awake, or default to
        /// follow service_sleep_after in yard.toml (15m when that is unset too).
        after: String,
    },
}

/// The database verbs of `yard <engine>` (recipes spec §9.1): list, create, connect, open, shell,
/// dump and import. Parsed on their own, as `yard <what was typed>`, since `yard db`, which they
/// came from, was removed in 0.1.11. Nothing here drops a database or makes users.
#[derive(Debug, Parser)]
#[command(disable_version_flag = true)]
pub struct EngineArgs {
    /// Print machine-readable JSON instead of human output.
    #[arg(long, global = true)]
    pub json: bool,

    /// Use this data root instead of YARD_ROOT or ~/.yard.
    #[arg(long, global = true, value_name = "PATH")]
    pub root: Option<PathBuf>,

    #[command(subcommand)]
    pub action: DbSub,
}

/// Which instance a `yard <engine>` database verb means.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct DbAt {
    /// The instance, e.g. mysql-8.4 (see yard services). Defaults to the database the
    /// project's .yard asks for, else the only MySQL or PostgreSQL instance.
    #[arg(long)]
    pub service: Option<String>,
    /// The site whose .yard picks the instance; defaults to the linked project that contains
    /// the current directory.
    #[arg(long)]
    pub site: Option<String>,
    /// The engine `yard <engine>` limits the choice to; never a flag.
    #[arg(skip)]
    pub engine: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum DbSub {
    /// List the databases on an instance (or every MySQL and PostgreSQL instance), with their
    /// size and number of tables. Wakes a sleeping instance.
    List {
        #[command(flatten)]
        at: DbAt,
    },
    /// Create a database: utf8mb4 with utf8mb4_unicode_ci on MySQL, UTF8 on PostgreSQL. A
    /// database that exists is left as it is.
    Create {
        /// Letters, digits, _ and -, at most 63 characters.
        name: String,
        #[command(flatten)]
        at: DbAt,
    },
    /// Show what a GUI client (TablePlus, Sequel Ace, DBeaver, DataGrip) needs to connect: host,
    /// port, user, password, socket and URL. Wakes nothing.
    Connect {
        /// The instance, e.g. mysql-8.4; defaults as for the other verbs, and outside a
        /// project every MySQL, PostgreSQL and Redis instance is shown.
        instance: Option<String>,
        /// The site whose .yard picks the instance.
        #[arg(long)]
        site: Option<String>,
    },
    /// Open a database in the app that handles mysql:// or postgresql:// URLs (TablePlus,
    /// Sequel Ace), waking the instance first. With no such app, it prints the details.
    Open {
        /// The database to open; without it, the server.
        name: Option<String>,
        #[command(flatten)]
        at: DbAt,
    },
    /// Log in with the instance's own client (mysql or psql, from its brew keg), on a database
    /// when one is named. Flags after -- go to the client, e.g. -- -e "show tables".
    Shell {
        /// The database; without it, the server (PostgreSQL's postgres database).
        name: Option<String>,
        #[command(flatten)]
        at: DbAt,
        /// Passed to the client; flags naming another server, user or database are refused.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Dump a database with mysqldump or pg_dump from the instance's keg. Flags after -- go to
    /// the tool, e.g. -- --single-transaction --routines, or -- -Fc for pg_dump's custom
    /// format. The file appears only once the dump has finished.
    Dump {
        name: String,
        /// Where to write it; defaults to <name>-<YYYY-MM-DD-HHMM>.sql in the current
        /// directory (.sql.gz with --compress, .dump with -Fc, .tar with -Ft, a directory with -Fd).
        file: Option<std::path::PathBuf>,
        /// gzip the SQL. pg_dump's -Fc, -Ft and -Fd compress themselves (-- -Z <level>).
        #[arg(long)]
        compress: bool,
        /// Replace a file that is already there.
        #[arg(long)]
        overwrite: bool,
        /// Progress as JSON lines on stderr, for Yard.app.
        #[arg(long, hide = true)]
        progress_json: bool,
        #[command(flatten)]
        at: DbAt,
        /// Passed to mysqldump or pg_dump; flags naming another server, database or output file
        /// are refused.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Import a dump into a database, creating it when it is missing: plain or gzipped SQL
    /// (from mysqldump, Sequel Ace, pg_dump), or pg_dump's -Fc, -Ft or -Fd output, read by
    /// content, not name. Statements that switch, create or drop a database stop the import
    /// before they run, and PostgreSQL ownership and grants are skipped. Import only dumps you
    /// trust: an import runs as the instance's superuser.
    Import {
        name: String,
        /// The dump file, or pg_dump -Fd's directory.
        file: std::path::PathBuf,
        /// Import into a database that already has tables.
        #[arg(long)]
        into_existing: bool,
        /// Keep a PostgreSQL dump's OWNER TO, GRANT and REVOKE statements (they name the old
        /// server's roles).
        #[arg(long)]
        keep_owners: bool,
        /// Progress as JSON lines on stderr, for Yard.app.
        #[arg(long, hide = true)]
        progress_json: bool,
        #[command(flatten)]
        at: DbAt,
        /// Passed to mysql, psql or pg_restore; flags naming another server or database, or
        /// commands that would run instead of the file, are refused.
        #[arg(last = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TunnelsCommand {
    /// Set up or forget a domain that yard tunnel --host may use.
    Domain {
        #[command(subcommand)]
        command: DomainCommand,
    },
    /// List the domains set up for named tunnels, and whether cloudflared is signed in for each.
    Domains,
}

#[derive(Debug, Subcommand)]
pub enum DomainCommand {
    /// Sign in to Cloudflare in your browser and pick a domain that yard tunnel --host may use.
    Add {
        /// The domain, as Cloudflare shows the zone, e.g. example.com.
        domain: String,
        /// The tunnel provider; cloudflared is the only one.
        #[arg(long, value_name = "NAME")]
        provider: Option<String>,
    },
    /// Forget a domain. Tunnels on it keep running; its sign-in stays.
    Remove { domain: String },
}

#[derive(Debug, Subcommand)]
pub enum EnginesAction {
    /// Load a recipe file without installing anything, and show the instance it would make:
    /// its ports, the command it runs and its yard env lines. Needs no daemon.
    Check { file: std::path::PathBuf },
    /// Install the program an engine's recipe pins (a download or an npm package) and move its
    /// instance onto it.
    Install { key: String },
}

#[derive(Debug, Subcommand)]
pub enum RuntimesAction {
    /// Load a runtime recipe file without installing anything, and show its shims, pin files
    /// and what each version would install. Needs no daemon.
    Check { file: std::path::PathBuf },
}

#[derive(Debug, Subcommand)]
pub enum SourceAction {
    /// Have brew trust a formula (tap/repo/name), or with --tap a whole tap.
    Trust {
        /// A formula such as minio/stable/minio, or a tap such as minio/stable with --tap.
        target: String,
        /// Trust every formula in the tap.
        #[arg(long)]
        tap: bool,
    },
    /// Have brew stop trusting a formula, or with --tap a whole tap.
    ///
    /// What is installed keeps serving, since Yard runs kegs by path, but brew will no
    /// longer load the formula to install, upgrade or remove it.
    Untrust {
        target: String,
        /// Untrust the whole tap.
        #[arg(long)]
        tap: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PortsAction {
    /// Probe every registered port now; works without yardd.
    Check,
    /// Give a unit a new port.
    Set { unit: String, port: u16 },
    /// Keep a unit on its port: Yard fails rather than move it.
    Pin { unit: String },
    /// Let Yard move a unit to a free port when its port is taken.
    Unpin { unit: String },
    /// Set the range automatic ports come from, e.g. 33000-33999.
    Range { range: String },
    /// Switch the port profile: standard (nginx on 8080/8443) or privileged (80/443).
    Profile { profile: ProfileArg },
}

#[derive(Debug, Subcommand)]
pub enum PhpAction {
    /// The installed builds, the default, the sites on each and its pool.
    List {
        /// Also list the supported lines that are not installed and each line's variants
        /// (refused by a yardd older than protocol 2.11, which would list the installed ones alone).
        #[arg(long)]
        available: bool,
    },
    /// Install a PHP build with brew, showing brew's output; Ctrl-C cancels: a line (7.0–8.5),
    /// or brew's thread-safe or debug variant of one (8.4-zts, 8.4-debug, 8.4-debug-zts). For
    /// a build of your own (8.4-<label>, from ~/.yard/runtimes/php/<build>.toml) it checks the
    /// build and installs nothing.
    Install { version: String },
    /// Remove a PHP build with brew; refused while it is the default, a site is isolated to
    /// it, or it has extensions you added. A build of your own is removed by deleting its file.
    Uninstall { version: String },
    /// Make an installed build the default for sites that are not isolated (default_php in
    /// yard.toml; Yard writes one itself while none is).
    Default { version: String },
    /// Read or change your php.ini overrides (php/<ver>/conf.d/99-overrides.ini).
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum NodeAction {
    /// Installed versions, the default and the sites on each; --available asks nodejs.org.
    List {
        /// Also list the newest release of each line on nodejs.org, or of one major.
        #[arg(long, value_name = "MAJOR", num_args = 0..=1)]
        available: Option<Option<u32>>,
    },
    /// Install a Node version (22, 22.17, 16.14.0, lts/iron, lts/*) with fnm; with none,
    /// the version this directory asks for. Ctrl-C cancels.
    Install {
        /// The version; without one, the .yard, .nvmrc or .node-version here decides.
        spec: Option<String>,
    },
    /// Remove an installed version, e.g. 16.14.0; refused while the default or a linked
    /// site has no other version to run.
    Uninstall {
        /// An installed version, as yard node list shows it.
        version: String,
    },
    /// Run sites and directories with no pin on this exact version (default_node in
    /// yard.toml); it must be installed. Yard writes one itself while none is.
    Default {
        /// The exact version, e.g. 22.23.5 (a line such as 22 is refused).
        spec: String,
    },
    /// Pin a site to a version, in its managed .yard or sites.toml.
    Use {
        /// The version, e.g. 22, 16.14.0 or lts/iron.
        spec: String,
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
    /// Remove a site's pin set with yard node use.
    Unuse {
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RuntimeAction {
    /// Installed versions of a runtime, the default and the sites on each.
    List {
        /// The runtime: composer, php or node (yard runtimes lists them).
        key: String,
    },
    /// Install a version: composer 2 (the current line), 2.2 (the LTS for PHP below 7.2.5) or
    /// an exact one such as 2.11.2. With none, the version this directory runs. Ctrl-C cancels.
    Install {
        /// The runtime: composer, php or node.
        key: String,
        /// The version; without one, the .yard here or the project's PHP decides.
        spec: Option<String>,
    },
    /// Remove an installed version; refused while the default or a linked site has no other
    /// version to run.
    Uninstall {
        /// The runtime: composer, php or node.
        key: String,
        /// An installed version, as yard runtime list shows it.
        version: String,
    },
    /// Run projects with no pin of their own on this exact version ([runtimes.<key>] default
    /// in yard.toml); it must be installed. Lists the sites whose PHP cannot run it.
    Default {
        /// The runtime: composer, php or node.
        key: String,
        /// The exact version, e.g. 2.11.2 (8.4 for php; a prefix such as 2 is refused).
        spec: String,
    },
    /// Pin a site to a version, in its managed .yard or sites.toml. A project's own .yard is
    /// yours to edit: [runtimes] composer = "2.2".
    Use {
        /// The runtime: composer, php or node.
        key: String,
        /// The version, e.g. 2.2.
        spec: String,
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
    /// Remove a site's pin set with yard runtime use.
    Unuse {
        /// The runtime: composer, php or node.
        key: String,
        /// The site; defaults to the site that contains the current directory.
        #[arg(long)]
        site: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Debug, Subcommand)]
pub enum ExtAction {
    /// The extensions Yard manages for a version, and the ones brew's PHP loads itself.
    List {
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Install an extension and load it: brew's shivammathur/extensions formula if there
    /// is one, else pecl; or a path to a built .so, which Yard copies. Checked with
    /// php -m, and rolled back if it does not load or you press Ctrl-C.
    Add {
        /// An extension name (redis, xdebug), a pinned pecl release (xdebug-2.9.8, for
        /// legacy PHP), or the path of a .so.
        name: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Load an extension again, without reinstalling it.
    Enable {
        name: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Stop loading an extension, without uninstalling it; works for ones PHP bundles.
    Disable {
        name: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Uninstall an extension (brew or pecl) or delete its copied .so, and forget it.
    Remove {
        name: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print an override's value.
    Get {
        key: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Set an override and reload that version's pool, e.g. memory_limit 1G.
    Set {
        key: String,
        value: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
    /// Remove an override and reload that version's pool.
    Unset {
        key: String,
        /// The PHP version; defaults to the default version.
        #[arg(long)]
        php: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum ProfileArg {
    /// nginx on 8080/8443; no root for nginx.
    #[value(alias = "trial")]
    Standard,
    /// nginx on 80/443, through sockets the root helper opens.
    #[value(alias = "default")]
    Privileged,
}

#[derive(Debug, Subcommand)]
pub enum HelperAction {
    /// Copy yard-helper to /Library/PrivilegedHelperTools and load its LaunchDaemon.
    Install,
    /// Unload the helper and remove it and Yard's /etc/resolver files.
    Uninstall,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::collections::BTreeSet;
    use yard_core::services::engines::YARD_COMMANDS;

    /// A recipe key may not be a Yard command, so `yard <key>` always reaches its engine: the
    /// reserved list is exactly the CLI's commands and aliases, plus `help`, `pgsql` and `db`.
    #[test]
    fn yard_commands_cover_the_cli() {
        // `db` stays reserved so `yard db` always says what replaced it.
        let mut names: BTreeSet<String> = ["help", "pgsql", "db"].map(str::to_string).into();
        for c in Cli::command().get_subcommands() {
            names.insert(c.get_name().to_string());
            names.extend(c.get_all_aliases().map(str::to_string));
        }
        let reserved: BTreeSet<String> = YARD_COMMANDS.iter().map(|s| s.to_string()).collect();
        assert_eq!(names, reserved);
    }
}
