//! vitro-server: the optional rendezvous server ("сервер связи").
//!
//! Run it on a machine both computers can reach (a rented server, or a home
//! computer with a forwarded port). It pairs a viewer with a host by ID and
//! copies bytes between them; the session inside is encrypted end to end, so
//! the server sees neither the screen nor the password.
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use vitro_core::code::DEFAULT_SERVER_PORT;
use vitro_core::relay::{serve, ServerConfig};

const HELP: &str = "\
vitro-server: the rendezvous server for Vitro

  vitro-server [--port N] [--key TEXT] [--bind ADDRESS] [--max N]

  --port N        TCP port to listen on (default 47048)
  --key TEXT      only programs that know this key may use the server;
                  the VITRO_SERVER_KEY variable does the same and keeps
                  the key out of the process list
  --bind ADDRESS  address to listen on (default 0.0.0.0, every interface)
  --max N         connections served at once (default 512)

In Vitro, open the advanced settings and put this machine's address (and
the key) into \"Server\" on both computers.";

/// Date and time in UTC, without a calendar library.
fn clock() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn say(line: String) {
    let out = std::io::stdout();
    let mut out = out.lock();
    let _ = writeln!(out, "{} {line}", clock());
    let _ = out.flush();
}

fn fail(text: &str) -> ! {
    eprintln!("vitro-server: {text}\n\n{HELP}");
    std::process::exit(2);
}

fn main() {
    let mut port = DEFAULT_SERVER_PORT;
    let mut bind = String::from("0.0.0.0");
    let mut key = std::env::var("VITRO_SERVER_KEY").unwrap_or_default();
    let mut max = 512usize;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = |name: &str| args.next().unwrap_or_else(|| fail(&format!("{name} needs a value")));
        match a.as_str() {
            "-h" | "--help" | "/?" => {
                println!("{HELP}");
                return;
            }
            "-V" | "--version" => {
                println!("vitro-server {}", vitro_core::version());
                return;
            }
            "--port" => port = value("--port").parse().ok().filter(|p| *p != 0).unwrap_or_else(|| fail("--port takes a number from 1 to 65535")),
            "--key" => key = value("--key"),
            "--bind" => bind = value("--bind"),
            "--max" => max = value("--max").parse().ok().filter(|n| *n >= 2).unwrap_or_else(|| fail("--max takes a number, 2 or more")),
            other => fail(&format!("unknown option {other}")),
        }
    }
    let key = key.trim().to_string();

    let listener = match TcpListener::bind((bind.as_str(), port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("vitro-server: cannot listen on {bind}:{port}: {e}");
            std::process::exit(1);
        }
    };
    say(format!("vitro-server {} listens on {bind}:{port} (TCP)", vitro_core::version()));
    if key.is_empty() {
        say("no key is set: anyone who knows this address can use the server to reach their own computers. Sessions stay encrypted and need the computer's password either way.".into());
    } else {
        say("a key is set: only programs with the same key can use the server".into());
    }
    serve(listener, ServerConfig { key, max_connections: max }, Arc::new(AtomicBool::new(false)), Arc::new(say));
}
