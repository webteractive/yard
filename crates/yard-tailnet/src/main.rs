//! `yard-tailnet`: one shared site's tailnet device, run by yardd as the unit `share-<site>`
//! (sharing spec §6). It answers yardd on its control socket and starts the device only when
//! yardd sends the node state.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use yard_tailnet::serve::{self, Config, Starter, TailnetNode};
use yard_tailnet::{Node, StartArgs};

const USAGE: &str = "usage: yard-tailnet --site <site> --device <name> --origin <port> --udp-port <port> --dir <path> --control <socket>";

struct Args {
    site: String,
    device: String,
    origin: u16,
    udp_port: u16,
    dir: PathBuf,
    control: PathBuf,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let (mut site, mut device, mut origin, mut udp_port, mut dir, mut control) =
        (None, None, None, None, None, None);
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let port = || value.parse::<u16>().map_err(|_| format!("{flag} takes a port, not {value:?}"));
        match flag.as_str() {
            "--site" => site = Some(value.clone()),
            "--device" => device = Some(value.clone()),
            "--origin" => origin = Some(port()?),
            "--udp-port" => udp_port = Some(port()?),
            "--dir" => dir = Some(PathBuf::from(&value)),
            "--control" => control = Some(PathBuf::from(&value)),
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    let missing = |what: &str| format!("{what} is missing");
    let device = device.ok_or_else(|| missing("--device"))?;
    if !yard_core::share::valid_device(&device) {
        return Err(format!("{device:?} is not a device name"));
    }
    Ok(Args {
        site: site.ok_or_else(|| missing("--site"))?,
        device,
        origin: origin.ok_or_else(|| missing("--origin"))?,
        udp_port: udp_port.ok_or_else(|| missing("--udp-port"))?,
        dir: dir.ok_or_else(|| missing("--dir"))?,
        control: control.ok_or_else(|| missing("--control"))?,
    })
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("--version") {
        println!("yard-tailnet {} ({})", env!("CARGO_PKG_VERSION"), env!("YARD_BUILD_COMMIT"));
        return ExitCode::SUCCESS;
    }
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("yard-tailnet: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("yard-tailnet: {e}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run(args))
}

async fn run(args: Args) -> ExitCode {
    let control = match serve::bind(&args.control) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("yard-tailnet: binding {}: {e}", args.control.display());
            return ExitCode::FAILURE;
        }
    };
    let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) else {
        eprintln!("yard-tailnet: cannot watch for SIGTERM");
        return ExitCode::FAILURE;
    };
    eprintln!("yard-tailnet: sharing {} as {}, waiting for yardd", args.site, args.device);
    let (device, dir, udp_port) = (args.device.clone(), args.dir.clone(), args.udp_port);
    let starter: Starter = Box::new(move |state| {
        let start = StartArgs { hostname: &device, dir: &dir, udp_port, state: state.as_deref() };
        Node::start(&start).map(|n| Box::new(n) as Box<dyn TailnetNode>).map_err(|e| e.0)
    });
    let config = Config {
        origin: args.origin,
        dns_wait: Duration::from_secs(1),
        listen_retry: Duration::from_secs(10),
    };
    tokio::select! {
        () = serve::serve(control, starter, config) => {}
        _ = term.recv() => eprintln!("yard-tailnet: stopping"),
    }
    let _ = std::fs::remove_file(&args.control);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> impl Iterator<Item = String> {
        s.split_whitespace().map(String::from).collect::<Vec<_>>().into_iter()
    }

    #[test]
    fn flags_are_read() {
        let a = parse(args(
            "--site blog --device awesome-squid-k7m2q9 --origin 29001 --udp-port 29002 --dir /r/tailnet/blog --control /r/run/share-blog.sock",
        ))
        .unwrap();
        assert_eq!(
            (a.site.as_str(), a.device.as_str(), a.origin, a.udp_port),
            ("blog", "awesome-squid-k7m2q9", 29001, 29002)
        );
        assert!(parse(args("--site blog")).is_err());
        assert!(
            parse(args("--device Bad_Name --site b --origin 1 --udp-port 2 --dir d --control c")).is_err()
        );
        assert!(parse(args("--origin x")).is_err());
    }
}
