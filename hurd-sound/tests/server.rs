use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hurd_sound::backend::WavBackend;
use hurd_sound::engine::{Engine, Ports, Process};
use hurd_sound::graph::{Direction, PortId};
use hurd_sound::remote::{run_client, ClientPorts, RemoteClient, RemoteProcess};
use hurd_sound::segment::Segment;
use hurd_sound::server::{self, PortInfo};
use hurd_sound::signal::channel;
use hurd_sound::Format;

const FMT: Format = Format { rate: 48_000, period: 64 };

struct Const { out: PortId }
impl Process for Const {
    fn process(&mut self, p: &mut Ports<'_>) { p.output(self.out).fill(0.25); }
}

struct Double;
impl RemoteProcess for Double {
    fn process(&mut self, p: &mut ClientPorts<'_>) {
        let x = p.input(0).to_vec();
        for (o, i) in p.output(1).iter_mut().zip(x) { *o = i * 2.0; }
    }
}

fn tmp(name: &str, ext: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("hurd-sound-srv-{}-{name}.{ext}", std::process::id()))
}

fn wait_cycles(h: &server::EngineHandle, n: u64) {
    let start = h.stats().unwrap().cycles;
    while h.stats().unwrap().cycles < start + n {
        std::thread::yield_now();
    }
}

#[test]
fn remote_client_is_silent_until_activated() {
    let wav = tmp("act", "wav");
    let segp = tmp("act", "seg");
    let ports = [("in", Direction::Input), ("out", Direction::Output)];

    let mut e = Engine::new(WavBackend::create(&wav, FMT, 1).unwrap());
    e.add_client_with("src", &[("out", Direction::Output)], |ids| Const { out: ids[0] }).unwrap();
    let (h, th) = server::spawn(e);

    let seg = Segment::create(&segp, FMT, &ports).unwrap();
    let (ssig, mut csig) = channel();
    let active = Arc::new(AtomicBool::new(false));
    let flag = active.clone();
    h.add_client("rem", &ports, Box::new(move |ids| {
        Box::new(RemoteClient::new(seg, ssig, ids.to_vec()).with_activation(flag)
            .with_timeout(Duration::from_secs(2)))
    })).unwrap();
    h.connect("src:out", "rem:in").unwrap();
    h.connect("rem:out", "system:playback_1").unwrap();
    assert!(h.ports().unwrap().contains(&PortInfo { name: "rem:out".into(), dir: Direction::Output }));
    assert_eq!(h.connections().unwrap().len(), 2);

    wait_cycles(&h, 20); // inactivo: silencio

    let p2 = segp.clone();
    let cl = std::thread::spawn(move || {
        let seg = Segment::open(&p2).unwrap();
        run_client(&seg, &mut csig, &mut Double).unwrap();
    });
    active.store(true, Ordering::Release);
    wait_cycles(&h, 20);
    h.stop().unwrap();
    let e = th.join().unwrap().unwrap();
    assert_eq!(e.stats().removed, 0);
    drop(e);
    cl.join().unwrap();

    let s: Vec<i16> = std::fs::read(&wav).unwrap()[44..].chunks(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let first_on = s.iter().position(|&v| v != 0).expect("nunca sonó");
    assert!(first_on >= 20 * 64, "sonó antes de activarse: {first_on}");
    assert!(s[first_on..].iter().all(|&v| (v - 16383).abs() <= 1));
    let _ = std::fs::remove_file(wav);
}

#[test]
fn dead_inactive_client_is_removed() {
    let wav = tmp("dead", "wav");
    let segp = tmp("dead", "seg");
    let ports = [("out", Direction::Output)];
    let (h, th) = server::spawn(Engine::new(WavBackend::create(&wav, FMT, 1).unwrap()));
    let seg = Segment::create(&segp, FMT, &ports).unwrap();
    let (ssig, csig) = channel();
    let flag = Arc::new(AtomicBool::new(false));
    h.add_client("rem", &ports, Box::new(move |ids| {
        Box::new(RemoteClient::new(seg, ssig, ids.to_vec()).with_activation(flag))
    })).unwrap();
    assert!(h.has_client("rem").unwrap());
    drop(csig); // el cliente "muere" sin activarse
    wait_cycles(&h, 3);
    assert!(!h.has_client("rem").unwrap());
    assert_eq!(h.stats().unwrap().removed, 1);
    h.stop().unwrap();
    th.join().unwrap().unwrap();
    let _ = std::fs::remove_file(wav);
}
