//! Control del servidor desde la línea de órdenes.
//!
//!   sndctl SERVIDOR ports | connections | clients | stats | format
//!   sndctl SERVIDOR connect ORIGEN DESTINO | disconnect ORIGEN DESTINO

use std::path::Path;
use hurd_sound::control::ServerPort;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("uso: sndctl SERVIDOR ports|connections|clients|stats|format|connect A B|disconnect A B");
        std::process::exit(64);
    }
    let s = ServerPort::lookup(Path::new(&a[0])).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let r = match (a[1].as_str(), &a[2..]) {
        ("ports", []) => s.ports().map(|v| for p in v { println!("{}\t{:?}", p.name, p.dir) }),
        ("connections", []) => s.connections().map(|v| for (x, y) in v { println!("{x} -> {y}") }),
        ("stats", []) => s.stats().map(|(c, m, r, l)|
            println!("ciclos {c}, xruns {m}, quitados {r}, ciclos tardíos de clientes {l}")),
        ("clients", []) => s.clients().map(|v| for (n, l) in v { println!("{n}\tciclos tardíos {l}") }),
        ("format", []) => s.format().map(|f| println!("{} Hz, periodo {}", f.rate, f.period)),
        ("connect", [x, y]) => s.connect(x, y),
        ("disconnect", [x, y]) => s.disconnect(x, y),
        _ => { eprintln!("orden desconocida"); std::process::exit(64) }
    };
    if let Err(e) = r { eprintln!("sndctl: {e}"); std::process::exit(1) }
}
