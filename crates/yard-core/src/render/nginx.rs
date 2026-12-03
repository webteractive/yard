//! nginx.conf, one server block per site, and the default site list (spec §5.2).

use super::quote::{html, nginx_str};
use super::{RenderCtx, header};
use crate::emailulator::MAIL_HOST_LABEL;
use crate::{PhpBuild, PhpVersion};
use std::fmt::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use yard_proto::{Need, SiteInfo, SiteKind};

fn q(p: &Path) -> String {
    nginx_str(&p.display().to_string())
}

pub fn nginx_main(ctx: &RenderCtx) -> String {
    let paths = ctx.paths;
    let run = paths.run_dir();
    let temp = |name: &str| q(&run.join("nginx").join(name));
    let http = ctx.http_port;
    format!(
        "{header}daemon off;
worker_processes auto;
pid {pid};
error_log {error_log};

events {{
    worker_connections 1024;
}}

http {{
    include {mime};
    default_type application/octet-stream;
    access_log off;
    sendfile on;
    client_max_body_size 1G;
    server_names_hash_bucket_size 128;
    client_body_temp_path {body};
    proxy_temp_path {proxy};
    fastcgi_temp_path {fastcgi};
    uwsgi_temp_path {uwsgi};
    scgi_temp_path {scgi};

    map $http_upgrade $connection_upgrade {{
        default upgrade;
        ''      close;
    }}

    # Unknown hosts get the list of sites Yard serves.
    server {{
        listen 127.0.0.1:{http} default_server;
        listen [::1]:{http} default_server;
        server_name _;
        root {default_root};
        index index.html;

        location / {{
            try_files /index.html =404;
        }}
    }}

    # Unknown hosts on the https port are refused, not handed to the first secured site.
    server {{
        listen 127.0.0.1:{https} ssl default_server;
        listen [::1]:{https} ssl default_server;
        server_name _;
        ssl_reject_handshake on;
    }}

    include {sites};
    include {services};
}}
",
        header = header(&paths.nginx_dir().join("overrides")),
        pid = q(&paths.nginx_pid()),
        error_log = q(&paths.logs_dir().join("nginx-error.log")),
        mime = q(&ctx.brew.nginx_mime_types()),
        body = temp("client_body"),
        proxy = temp("proxy"),
        fastcgi = temp("fastcgi"),
        uwsgi = temp("uwsgi"),
        scgi = temp("scgi"),
        default_root = q(&paths.nginx_default_dir()),
        https = ctx.https_port,
        sites = q(&paths.nginx_sites_dir().join("*.conf")),
        services = q(&paths.nginx_services_dir().join("*.conf")),
    )
}

/// The loopback listener a site's tunnel connects to (tunnels spec §9): its registry port,
/// and the header carrying the visitor's address, which only loopback may set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TunnelListener {
    pub port: u16,
    pub real_ip_header: &'static str,
}

/// The loopback listener a site's share connects to (sharing spec §6): its registry port.
/// `yard-tailnet` opens each connection with a PROXY protocol v1 header naming the visitor's
/// tailnet address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareListener {
    pub port: u16,
}

/// Which `X-Forwarded-*` headers a reverse proxy sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forwarded {
    /// A browser on this Mac: the scheme and the port it used, and its address list.
    Local,
    /// A tunnel: the visitor reached Cloudflare over https, and `$remote_addr` is the visitor
    /// (from the real-IP header). A client's own `X-Forwarded-For` arrives with the visitor
    /// appended, so it is not passed on.
    Tunnel,
}

/// A site's server blocks. With `wake` (a PHP site whose `.yard` lists services), each PHP
/// request first asks yardd to wake the site's sleeping services (M4e spec §5.1). With
/// `tunnel`, a loopback-only block for the site's tunnel follows them, and with `share` one for
/// its share.
pub fn nginx_site(
    ctx: &RenderCtx,
    site: &SiteInfo,
    wake: bool,
    tunnel: Option<&TunnelListener>,
    share: Option<&ShareListener>,
) -> String {
    let override_file = ctx.paths.nginx_override(&site.name);
    let tls = site.secure.then(|| (ctx.paths.cert(&site.name), ctx.paths.cert_key(&site.name)));
    let host = &site.host;
    let body = site_body(ctx, site, wake, false);
    let mut conf = server_blocks(ctx, &format!("{host} *.{host}"), &body, &override_file, tls);
    if let Some(t) = tunnel {
        conf.push_str(&tunnel_block(ctx, site, wake, t));
    }
    if let Some(l) = share {
        conf.push_str(&share_block(ctx, site, wake, l));
    }
    conf
}

/// The share's server block. Like the tunnel's, it answers any `Host` on its own port, which
/// only `yard-tailnet` dials, and is plain http: TLS ends in the tailnet device. Each
/// connection starts with a PROXY header, so `$remote_addr` is the visitor's tailnet address;
/// PHP sees `HTTPS=on` and a proxied app the visitor's https host, as through a tunnel. A
/// tunnel's override is not included: the share is not public.
fn share_block(ctx: &RenderCtx, site: &SiteInfo, wake: bool, l: &ShareListener) -> String {
    let body = site_body(ctx, site, wake, true);
    format!(
        "
# Share listener: only yard-tailnet ({unit}) connects here.
server {{
    listen 127.0.0.1:{port} proxy_protocol;
    server_name _;
    client_max_body_size 1G;
    set_real_ip_from 127.0.0.1;
    real_ip_header proxy_protocol;

{body}
    include {over};
}}
",
        unit = crate::share::unit(&site.name),
        port = l.port,
        over = q(&ctx.paths.nginx_override(&site.name)),
    )
}

/// The tunnel's server block. It answers any `Host` on its own port, which only cloudflared
/// dials, so the default server and the site list are never reachable through it. It is
/// plain http whether or not the site is secured: TLS ends at Cloudflare's edge.
fn tunnel_block(ctx: &RenderCtx, site: &SiteInfo, wake: bool, t: &TunnelListener) -> String {
    let body = site_body(ctx, site, wake, true);
    format!(
        "
# Tunnel listener: only cloudflared ({unit}) connects here.
server {{
    listen 127.0.0.1:{port};
    server_name _;
    client_max_body_size 1G;
    set_real_ip_from 127.0.0.1;
    real_ip_header {header};

{body}
    include {over};
    include {tunnel_over};
}}
",
        unit = crate::tunnel::unit(&site.name),
        port = t.port,
        header = t.real_ip_header,
        over = q(&ctx.paths.nginx_override(&site.name)),
        tunnel_over = q(&ctx.paths.tunnel_override(&site.name)),
    )
}

/// What a site's server block serves. `tunnelled` tells PHP the visitor's connection is
/// https on 443, and makes a proxy send the tunnel's `X-Forwarded-*`.
fn site_body(ctx: &RenderCtx, site: &SiteInfo, wake: bool, tunnelled: bool) -> String {
    match &site.kind {
        // Every request gets the page naming what the `.yard` needs, with a 503.
        SiteKind::Php { .. } if site.needs_setup() => format!(
            "    root {root};
    error_page 503 /{name}.html;

    location / {{
        return 503;
    }}

    location = /{name}.html {{
        internal;
    }}
",
            root = q(&ctx.paths.nginx_setup_dir()),
            name = site.name,
        ),
        SiteKind::Php { docroot, php, .. } => {
            let socket = php
                .parse::<PhpBuild>()
                .map(|b| ctx.paths.fpm_socket(&b))
                .unwrap_or_else(|_| ctx.paths.fpm_socket(&PhpVersion::FIRST_DEFAULT.into()));
            let (ask, wake_block) = if wake {
                (WAKE_ASK, format!("\n{}", wake_location(&ctx.paths.wake_socket(), &site.name)))
            } else {
                ("", String::new())
            };
            format!(
                "    root {root};
    index index.php index.html;
    charset utf-8;

    location / {{
        try_files $uri $uri/ /index.php?$query_string;
    }}

    location ~ \\.php$ {{
{ask}        fastcgi_split_path_info ^(.+\\.php)(/.+)$;
        fastcgi_pass {pass};
        fastcgi_index index.php;
        include {params};
{https}        fastcgi_param SCRIPT_FILENAME $realpath_root$fastcgi_script_name;
        fastcgi_param PATH_INFO $fastcgi_path_info;
        fastcgi_read_timeout 3600;
    }}

    location ~ /\\.(?!well-known).* {{
        deny all;
    }}
{wake_block}",
                root = nginx_str(docroot),
                pass = nginx_str(&format!("unix:{}", socket.display())),
                params = q(&ctx.brew.nginx_fastcgi_params()),
                // Through a tunnel, a visitor's own X-Forwarded-* are replaced, as the proxy
                // branch does (P4): an app trusting every proxy must not build URLs on them.
                https = if tunnelled {
                    "        fastcgi_param HTTPS on;\n        fastcgi_param SERVER_PORT 443;\n        \
                     fastcgi_param HTTP_X_FORWARDED_FOR $remote_addr;\n        \
                     fastcgi_param HTTP_X_FORWARDED_PROTO https;\n        \
                     fastcgi_param HTTP_X_FORWARDED_HOST $host;\n        \
                     fastcgi_param HTTP_X_FORWARDED_PORT 443;\n"
                } else {
                    ""
                },
            )
        }
        SiteKind::Proxy { target } => {
            let forwarded = if tunnelled { Forwarded::Tunnel } else { Forwarded::Local };
            proxy_location(target, "$host", "", forwarded)
        }
        // yardd builds every site it renders; `Other` exists only for a client.
        SiteKind::Other => String::new(),
    }
}

/// The lines a PHP location starts with to ask before PHP runs ([`wake_location`]). yardd's
/// one refusal, a `403`, becomes `@yard_wake_refused`'s 503.
pub const WAKE_ASK: &str =
    "        auth_request /__yard_wake;\n        error_page 403 = @yard_wake_refused;\n";

/// The subrequest a PHP location makes with `auth_request /__yard_wake;`: yardd's wake socket
/// answers once `site`'s services are up (at most 10 s, which `proxy_read_timeout` outlasts).
/// Any error, a missing socket and a timeout included, falls through to an empty `204`, so a
/// request never fails because yardd could not wake a service. The exception is yardd's `403`:
/// another program holds a port the site's services need, and could pose as the database, so
/// the page is a 503 that says so rather than PHP talking to it. The client's headers, cookies
/// included, and body stay out of the ask: yardd needs only the path. The whole URL is one quoted
/// argument: nginx rejects a quoted socket path inside `http://unix:…:`.
pub fn wake_location(wake_socket: &Path, site: &str) -> String {
    format!(
        "    location = /__yard_wake {{
        internal;
        proxy_pass {url};
        proxy_pass_request_headers off;
        proxy_pass_request_body off;
        proxy_set_header Content-Length \"\";
        proxy_read_timeout 15s;
        proxy_intercept_errors on;
        error_page 400 401 404 500 502 503 504 = @yard_wake_skipped;
    }}

    location @yard_wake_skipped {{
        return 204;
    }}

    location @yard_wake_refused {{
        default_type text/plain;
        return 503 \"A service this site needs cannot start: another program holds its port. Run yard doctor to see which.\\n\";
    }}
",
        url = nginx_str(&format!("http://unix:{}:/wake/{site}?wait=10", wake_socket.display())),
    )
}

/// The `location /` of a reverse proxy to `target`, which sends `host` as `Host`. Locally it
/// keeps the port the browser used in `X-Forwarded-Host` (`$http_host`; `$host` would drop
/// it); through a tunnel the public host has no port. `extra` is more lines for the block,
/// each ending in a newline.
fn proxy_location(target: &str, host: &str, extra: &str, forwarded: Forwarded) -> String {
    let (xff, proto, xfh) = match forwarded {
        Forwarded::Local => ("$proxy_add_x_forwarded_for", "$scheme", "$http_host"),
        Forwarded::Tunnel => ("$remote_addr", "https", "$host"),
    };
    format!(
        "    location / {{
        proxy_pass {target};
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host {host};
        proxy_set_header X-Forwarded-For {xff};
        proxy_set_header X-Forwarded-Proto {proto};
        proxy_set_header X-Forwarded-Host {xfh};
        proxy_read_timeout 3600;
{extra}    }}
",
        target = nginx_str(target),
    )
}

/// The http server block, or with `tls` (certificate and key) the redirect to https plus the
/// https block, each ending with the user's `override_file`.
fn server_blocks(
    ctx: &RenderCtx,
    server_name: &str,
    body: &str,
    override_file: &Path,
    tls: Option<(PathBuf, PathBuf)>,
) -> String {
    let http = ctx.http_port;
    let header = header(override_file);
    let override_file = q(override_file);
    let Some((cert, key)) = tls else {
        return format!(
            "{header}server {{
    listen 127.0.0.1:{http};
    listen [::1]:{http};
    server_name {server_name};
    client_max_body_size 1G;

{body}
    include {override_file};
}}
"
        );
    };
    // A secured host answers http with a redirect to the same path over https.
    let https = ctx.https_port;
    let port = if https == 443 { String::new() } else { format!(":{https}") };
    let (cert, key) = (q(&cert), q(&key));
    format!(
        "{header}server {{
    listen 127.0.0.1:{http};
    listen [::1]:{http};
    server_name {server_name};
    return 301 https://$host{port}$request_uri;
}}

server {{
    listen 127.0.0.1:{https} ssl;
    listen [::1]:{https} ssl;
    server_name {server_name};
    client_max_body_size 1G;
    ssl_certificate {cert};
    ssl_certificate_key {key};
    ssl_protocols TLSv1.2 TLSv1.3;

{body}
    include {override_file};
}}
"
    )
}

/// `nginx/services/<name>.conf`: `<name>.<tld>` proxied to a service's web console on
/// `upstream_port` (MinIO's, spec 5.4; any engine's console, recipes spec §6). It is not a site.
/// `Host` is the upstream's own address when the engine asks for it (MinIO's console checks it),
/// else the browser's; the browser's host and port go in `X-Forwarded-Host` either way. A
/// secured block's certificate is `certs/services/<name>.pem`. The block ends with
/// `override_file`: MinIO's `services/minio/overrides.conf`, else `nginx/overrides/<name>.conf`.
pub fn service_site(
    ctx: &RenderCtx,
    name: &str,
    upstream_port: u16,
    secure: bool,
    host: crate::services::engines::HostHeader,
    override_file: &Path,
) -> String {
    let upstream = format!("127.0.0.1:{upstream_port}");
    let host = match host {
        crate::services::engines::HostHeader::Upstream => upstream.clone(),
        crate::services::engines::HostHeader::Client => "$http_host".to_string(),
    };
    let body = proxy_location(&format!("http://{upstream}"), &host, "", Forwarded::Local);
    let certs = ctx.paths.services_certs_dir();
    let tls = secure.then(|| (certs.join(format!("{name}.pem")), certs.join(format!("{name}.key"))));
    server_blocks(ctx, &format!("{name}.{}", ctx.tld), &body, override_file, tls)
}

/// `mail.<tld>`: emailulator's web UI, whoever serves it (emailulator spec §10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailHost {
    /// `mail.<tld>`.
    pub host: String,
    /// emailulator's HTTP address, on loopback.
    pub upstream: SocketAddr,
    /// emailulator was started with `--tls-cert`.
    pub upstream_tls: bool,
    pub secure: bool,
}

/// `nginx/services/emailulator.conf`. Like a service's console it is not a site, and `Host`
/// is emailulator's own address: with no auth token its DNS-rebinding guard refuses any other,
/// and `server_name` does that guard's job here. Its event stream is not buffered, and the
/// body limit is emailulator's largest message. A secured block's certificate is
/// `certs/services/emailulator.pem`; the block ends with `nginx/overrides/mail.conf`.
pub fn mail_host(ctx: &RenderCtx, m: &MailHost) -> String {
    let scheme = if m.upstream_tls { "https" } else { "http" };
    let upstream = m.upstream.to_string();
    // The upstream is loopback and its certificate emailulator's own.
    let verify = if m.upstream_tls { "        proxy_ssl_verify off;\n" } else { "" };
    let extra = format!("        proxy_buffering off;\n        client_max_body_size 25m;\n{verify}");
    let body = proxy_location(&format!("{scheme}://{upstream}"), &upstream, &extra, Forwarded::Local);
    let certs = ctx.paths.services_certs_dir();
    let tls = m.secure.then(|| (certs.join("emailulator.pem"), certs.join("emailulator.key")));
    let server_name = format!("{host} *.{host}", host = m.host);
    server_blocks(ctx, &server_name, &body, &ctx.paths.nginx_override(MAIL_HOST_LABEL), tls)
}

/// What a site whose `.yard` is not met says instead of serving the project.
fn setup_text(site: &SiteInfo) -> String {
    if let Some(e) = &site.project_error {
        let file = site.project_file.as_deref().unwrap_or(".yard");
        return format!("{}'s .yard does not parse: {}\nEdit {file} to fix it.\n", site.name, e.message);
    }
    let path = match &site.kind {
        SiteKind::Php { path, .. } => path.as_str(),
        SiteKind::Proxy { .. } | SiteKind::Other => "",
    };
    let list = Need::describe_all(&site.needs);
    let mut text = format!("{} needs {list}.\n", site.name);
    // With no .yard, the PHP the site runs is its only need, and yard init names none.
    if site.project_file.is_none()
        && let [Need::Php { php }] = site.needs.as_slice()
    {
        let _ = writeln!(text, "Run yard php install {php} to install it.");
        return text;
    }
    // What Yard installs goes through yard init; the rest (emailulator) is the user's to run.
    let (installs, manual): (Vec<Need>, Vec<Need>) = site.needs.iter().cloned().partition(Need::installable);
    if !installs.is_empty() {
        let what = match (installs.len(), manual.is_empty()) {
            (_, false) => Need::describe_all(&installs),
            (1, true) => "it".to_string(),
            (_, true) => "them".to_string(),
        };
        let _ = writeln!(text, "Run yard init in {path} to install {what}.");
    }
    for need in &manual {
        let _ = writeln!(text, "Install {} with: {}", need.describe(), need.command());
    }
    text
}

/// `nginx/setup/<site>.html`, served with a 503 while the site's `.yard` is not met.
pub fn setup_page(ctx: &RenderCtx, site: &SiteInfo) -> String {
    let name = html(&site.name);
    format!(
        "<!-- Generated by Yard — edit {over} instead -->
<!doctype html>
<html lang=\"en\">
<head><meta charset=\"utf-8\"><title>{name} needs setup</title></head>
<body>
  <h1>{name} needs setup</h1>
  <pre>{text}</pre>
</body>
</html>
",
        over = html(&ctx.paths.nginx_override(&site.name).display().to_string()),
        text = html(&setup_text(site)),
    )
}

pub fn default_index(ctx: &RenderCtx, sites: &[SiteInfo]) -> String {
    let mut items = String::new();
    for s in sites {
        let _ = writeln!(items, "    <li><a href=\"{}\">{}</a></li>", html(&s.url), html(&s.host));
    }
    if sites.is_empty() {
        items.push_str(
            "    <li>No sites yet. Serve a project with <code>yard link</code>, run inside it.</li>\n",
        );
    }
    format!(
        "<!-- Generated by Yard — edit {sites_toml} instead -->
<!doctype html>
<html lang=\"en\">
<head><meta charset=\"utf-8\"><title>Yard</title></head>
<body>
  <h1>Yard</h1>
  <p>No site answers to this host name. Sites on .{tld}:</p>
  <ul>
{items}  </ul>
</body>
</html>
",
        sites_toml = html(&ctx.paths.sites_toml().display().to_string()),
        tld = html(ctx.tld),
    )
}
