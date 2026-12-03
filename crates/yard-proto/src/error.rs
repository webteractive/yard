//! The error every Yard API call and CLI command reports (spec §6.3).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// Stable error codes. Never rename a variant: clients branch on the string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    ConfigInvalid,
    PortInUse,
    PortConflict,
    BrewMissing,
    FormulaMissing,
    PhpNotInstalled,
    /// A PHP version is the default or a site's, so it cannot be removed.
    PhpInUse,
    NginxConfigInvalid,
    HelperNotInstalled,
    HelperRefused,
    SiteNotFound,
    InvalidArgument,
    ResolverForeign,
    ProtocolMismatch,
    MethodNotFound,
    InvalidRequest,
    /// Reported by the CLI when `yardd` does not answer on its socket.
    DaemonNotRunning,
    /// A command a job ran (brew, pecl) exited non-zero; `data.tail` has its last lines.
    JobFailed,
    /// A job was cancelled (`jobs.cancel`, or Ctrl-C in the CLI) before it finished.
    JobCancelled,
    /// No queued or running job has that id: it never existed, or it has finished.
    JobNotFound,
    /// An extension installed but `php -m` does not list it; `data.output` has its output.
    ExtVerifyFailed,
    /// `yard.toml` manages no extension of that name for the version, and brew loads none.
    ExtNotFound,
    /// `yard trust` ran `security`, but the login keychain still does not trust the CA.
    CaNotTrusted,
    /// `yard untrust` ran `security`, but the CA is still trusted, for instance by trust
    /// settings outside the login keychain.
    CaStillTrusted,
    /// A setting the site's `.yard` owns was to be changed by a command; edit the file.
    SiteHasProjectFile,
    /// A `.yard` needs something installed and nobody said yes; `data.needs` lists it.
    NeedsInstall,
    /// A `.yard` does not parse or has an unknown key; `data` has the file and line.
    ProjectFileInvalid,
    /// `yard init` would take a name another directory or proxy already serves;
    /// `data` has `name` and `serves`. `replace` moves that site here.
    SiteNameTaken,
    /// `yard init --local` was moving the managed `.yard` into the project when a `.yard`
    /// appeared there; `data.file` names it. (A `.yard` already there is applied instead.)
    ProjectFileExists,
    /// No service instance has that name; `yard services` lists them.
    ServiceNotFound,
    /// That service instance is already added.
    ServiceExists,
    /// A site's `.yard` lists the instance, so removing it needs confirmation or `--yes`;
    /// `data.sites` names them.
    ServiceInUse,
    /// The engine has no such line in brew; `data.available` lists the lines it has.
    ServiceVersionUnsupported,
    /// Homebrew does not trust the formula's tap (`brew trust`); `data` names the tap and formula.
    FormulaUntrusted,
    /// The command removes data or trusts a source and needs a yes it did not get.
    NeedsConfirmation,
    /// A Node version a project or command asks for is not installed.
    NodeMissing,
    /// A Node version is the only one the default or a linked site resolves to, so it
    /// cannot be removed.
    NodeInUse,
    /// No emailulator binary where Yard looks; `data.searched` lists the paths tried.
    EmailulatorNotFound,
    /// The service is run by something other than Yard (emailulator's LaunchAgent), so Yard
    /// does not start, stop or remove it; `data` names the `label` and `pid`.
    ServiceExternal,
    /// A named tunnel needs Cloudflare and its domain's certificate is missing.
    TunnelNotLoggedIn,
    /// `--host` is under no domain set up with `yard tunnels domain add`.
    TunnelDomainNotSetUp,
    /// Domains are set up and there is no terminal to ask quick or named in.
    TunnelKindRequired,
    /// `yard-<site>` exists in the Cloudflare account, but Yard did not make it.
    TunnelExists,
    /// The site has no tunnel, or `--tunnel` names none.
    TunnelNotFound,
    /// The tunnel's credentials file is gone.
    TunnelCredentialsMissing,
    /// A DNS record for the host already exists; `--overwrite-dns` replaces it.
    TunnelDnsExists,
    /// `cloudflared tunnel route dns` failed otherwise; `data.output` has its output.
    TunnelDnsFailed,
    /// The tunnel did not connect to Cloudflare in time; `data.tail` has its log.
    TunnelNotReady,
    /// `unlink` or `unproxy` of a site on the internet through a named tunnel.
    SiteTunnelled,
    /// `unlink` or `unproxy` of a site shared on the tailnet; the hint names `yard unshare`.
    SiteShared,
    /// The site has no share.
    ShareNotFound,
    /// The `yard-tailnet` binary is not beside yardd.
    TailnetMissing,
    /// A `yard db` command could mean more than one instance; the message names them.
    DbServiceAmbiguous,
    /// There is no MySQL or PostgreSQL instance for a `yard db` command.
    DbNoService,
    /// `yard db` works on MySQL and PostgreSQL only (and `connect` on Redis too).
    DbUnsupportedEngine,
    /// An import into a database that already has tables, without `--into-existing`.
    DbNotEmpty,
    /// A flag passed after `--` that would point the tool at another server, database or file.
    DbFlagReserved,
    /// An import's dump switches, creates or drops a database; `data.database` names it.
    DbDumpSwitchesDatabase,
    /// No app opens the instance's URL scheme (CLI only).
    DbNoHandler,
    /// A database tool exited non-zero; `data.tail` has its last lines.
    DbToolFailed,
    /// The file to write is already there.
    FileExists,
    /// The instance was stopped with `yard service stop`, so Yard does not start it.
    ServiceStopped,
    /// The instance did not come up in time after a wake.
    ServiceWakeTimeout,
    /// An instance or a `.yard` names an engine this Mac has no recipe for.
    EngineUnknown,
    /// A recipe file did not load; the message is `<file>:<line>: <why>`.
    EngineRecipeInvalid,
    /// The program an instance runs (a download or npm install root) is not installed.
    EngineNotInstalled,
    /// A downloaded file's SHA-256 is not the one its recipe names.
    DownloadHashMismatch,
    /// A `path` recipe names a program Yard will not run (Herd's, DBngin's, Postgres.app's).
    PathNotAllowed,
    /// brew will not install a formula beside a linked one that ships the same binaries
    /// (Valkey beside Redis); the hint names the formula to unlink, which Yard never does.
    FormulaConflict,
    /// The runtime version a project or command asks for (Composer's, say) is not installed.
    RuntimeMissing,
    /// A runtime version is the only one the default or a linked site resolves to, so it
    /// cannot be removed.
    RuntimeInUse,
    /// A runtime recipe does not load; the message names its file and line.
    RuntimeRecipeInvalid,
    /// No runtime has that key (a `[runtimes]` key in a `.yard`, a `yard runtime` argument).
    RuntimeUnknown,
    Internal,
    /// A code a newer yardd sends that this build does not know (`"OTHER"`); never sent.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YardError {
    pub code: ErrorCode,
    pub message: String,
    /// The exact command or step that fixes it, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl YardError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), hint: None, data: None }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn internal(message: impl fmt::Display) -> Self {
        Self::new(ErrorCode::Internal, message.to_string())
    }
}

impl fmt::Display for YardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for YardError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn error_serializes_with_string_code() {
        let e = YardError::new(ErrorCode::PortInUse, "port 8080 is in use")
            .with_hint("yard ports set nginx-http <port>");
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({"code":"PORT_IN_USE","message":"port 8080 is in use","hint":"yard ports set nginx-http <port>"})
        );
    }

    #[test]
    fn daemon_not_running_has_a_stable_code() {
        let v = serde_json::to_value(ErrorCode::DaemonNotRunning).unwrap();
        assert_eq!(v, json!("DAEMON_NOT_RUNNING"));
        assert_eq!(serde_json::to_value(ErrorCode::CaNotTrusted).unwrap(), json!("CA_NOT_TRUSTED"));
        assert_eq!(serde_json::to_value(ErrorCode::CaStillTrusted).unwrap(), json!("CA_STILL_TRUSTED"));
        assert_eq!(
            serde_json::to_value(ErrorCode::SiteHasProjectFile).unwrap(),
            json!("SITE_HAS_PROJECT_FILE")
        );
        assert_eq!(serde_json::to_value(ErrorCode::NeedsInstall).unwrap(), json!("NEEDS_INSTALL"));
        assert_eq!(serde_json::to_value(ErrorCode::SiteNameTaken).unwrap(), json!("SITE_NAME_TAKEN"));
        assert_eq!(
            serde_json::to_value(ErrorCode::ProjectFileInvalid).unwrap(),
            json!("PROJECT_FILE_INVALID")
        );
        for (code, name) in [
            (ErrorCode::ProjectFileExists, "PROJECT_FILE_EXISTS"),
            (ErrorCode::ServiceNotFound, "SERVICE_NOT_FOUND"),
            (ErrorCode::ServiceExists, "SERVICE_EXISTS"),
            (ErrorCode::ServiceInUse, "SERVICE_IN_USE"),
            (ErrorCode::ServiceVersionUnsupported, "SERVICE_VERSION_UNSUPPORTED"),
            (ErrorCode::FormulaUntrusted, "FORMULA_UNTRUSTED"),
            (ErrorCode::NeedsConfirmation, "NEEDS_CONFIRMATION"),
            (ErrorCode::NodeMissing, "NODE_MISSING"),
            (ErrorCode::NodeInUse, "NODE_IN_USE"),
            (ErrorCode::EmailulatorNotFound, "EMAILULATOR_NOT_FOUND"),
            (ErrorCode::ServiceExternal, "SERVICE_EXTERNAL"),
            (ErrorCode::DbServiceAmbiguous, "DB_SERVICE_AMBIGUOUS"),
            (ErrorCode::DbNoService, "DB_NO_SERVICE"),
            (ErrorCode::DbUnsupportedEngine, "DB_UNSUPPORTED_ENGINE"),
            (ErrorCode::DbNotEmpty, "DB_NOT_EMPTY"),
            (ErrorCode::DbFlagReserved, "DB_FLAG_RESERVED"),
            (ErrorCode::DbDumpSwitchesDatabase, "DB_DUMP_SWITCHES_DATABASE"),
            (ErrorCode::DbNoHandler, "DB_NO_HANDLER"),
            (ErrorCode::DbToolFailed, "DB_TOOL_FAILED"),
            (ErrorCode::FileExists, "FILE_EXISTS"),
            (ErrorCode::ServiceStopped, "SERVICE_STOPPED"),
            (ErrorCode::ServiceWakeTimeout, "SERVICE_WAKE_TIMEOUT"),
            (ErrorCode::EngineUnknown, "ENGINE_UNKNOWN"),
            (ErrorCode::EngineRecipeInvalid, "ENGINE_RECIPE_INVALID"),
            (ErrorCode::EngineNotInstalled, "ENGINE_NOT_INSTALLED"),
            (ErrorCode::DownloadHashMismatch, "DOWNLOAD_HASH_MISMATCH"),
            (ErrorCode::PathNotAllowed, "PATH_NOT_ALLOWED"),
            (ErrorCode::FormulaConflict, "FORMULA_CONFLICT"),
            (ErrorCode::RuntimeMissing, "RUNTIME_MISSING"),
            (ErrorCode::RuntimeInUse, "RUNTIME_IN_USE"),
            (ErrorCode::RuntimeRecipeInvalid, "RUNTIME_RECIPE_INVALID"),
            (ErrorCode::RuntimeUnknown, "RUNTIME_UNKNOWN"),
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), json!(name));
        }
    }

    #[test]
    fn error_round_trips_with_data() {
        let e = YardError::new(ErrorCode::ConfigInvalid, "bad toml")
            .with_data(json!({"file": "yard.toml", "line": 2}));
        let back: YardError = serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
        assert_eq!(back, e);
        assert_eq!(e.to_string(), "bad toml");
    }
}
