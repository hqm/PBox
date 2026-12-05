//! Simulation thread: runs the engine as fast as allowed, and at the sample rate
//! hands a copy of the state to an extractor thread that builds the point list.
//! If the extractor is still busy, that sample is skipped; the GPU never waits
//! on the display. (With "every phase" on, it samples after every phase and
//! waits instead, so trails miss nothing.)

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use salt_gpu::points::{extract, Point};
use salt_gpu::{make_engine, seeds, Dims, Engine, Sample};

use crate::trail::{Trail, TrailMode, TrailSettings};

#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub engine: String,
    pub dims: Dims,
    pub seed: String,
    pub density: f64,
    pub rng: u64,
}

pub enum Cmd {
    Run(bool),
    Step(u32),
    Reverse,
    Reset(Setup),
    /// Samples per second sent to the display.
    SampleHz(f64),
    /// Phases per second, or `None` for as fast as the engine goes.
    Speed(Option<f64>),
    MaxPoints(usize),
    Trail(TrailMode, usize),
    ClearTrail,
    /// Sample after every phase and never skip one (caps speed to the display).
    EveryPhase(bool),
}

/// One sample on its way to the extractor.
struct Job {
    sample: Sample,
    clock: i32,
    dims: Dims,
    max_points: usize,
    trail: TrailSettings,
}

const NO_TRAIL: TrailSettings = TrailSettings { mode: TrailMode::Off, capacity: 200_000, epoch: 0 };

/// What the display draws: one sampled state.
pub struct Frame {
    pub seq: u64,
    pub points: Vec<Point>,
    pub population: usize,
    pub stride: usize,
    pub clock: i32,
    pub dims: Dims,
}

#[derive(Clone, Default)]
pub struct Stats {
    pub engine: String,
    pub clock: i64,
    pub running: bool,
    pub forward: bool,
    /// Measured over the last ~half second of running.
    pub phases_per_sec: f64,
    pub ms_per_phase: f64,
    pub samples_per_sec: f64,
    pub extract_ms: f64,
    pub error: Option<String>,
}

pub struct Shared {
    pub frame: Mutex<Option<Arc<Frame>>>,
    pub stats: Mutex<Stats>,
    pub trail: Mutex<Trail>,
}

pub struct Sim {
    pub tx: Sender<Cmd>,
    pub shared: Arc<Shared>,
}

impl Sim {
    pub fn start(setup: Setup, repaint: impl Fn() + Send + Sync + 'static) -> Sim {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            frame: Mutex::new(None),
            stats: Mutex::new(Stats::default()),
            trail: Mutex::new(Trail::new(NO_TRAIL)),
        });
        let repaint = Arc::new(repaint);

        let (stx, srx) = mpsc::sync_channel::<Job>(1);
        let (sh, rp) = (shared.clone(), repaint.clone());
        thread::Builder::new().name("salt-extract".into()).spawn(move || extractor(srx, sh, rp)).unwrap();

        let sh = shared.clone();
        thread::Builder::new().name("salt-sim".into()).spawn(move || run(setup, rx, stx, sh, repaint)).unwrap();
        Sim { tx, shared }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

fn extractor(rx: Receiver<Job>, shared: Arc<Shared>, repaint: Arc<dyn Fn() + Send + Sync>) {
    let mut seq = 0;
    let mut window = (Instant::now(), 0u32);
    while let Ok(job) = rx.recv() {
        let t = Instant::now();
        let (clock, dims) = (job.clock, job.dims);
        let p = extract(&job.sample, job.max_points);
        drop(job.sample);
        shared.trail.lock().unwrap().add(job.trail, &p.points);
        seq += 1;
        let frame = Frame { seq, points: p.points, population: p.population, stride: p.stride, clock, dims };
        *shared.frame.lock().unwrap() = Some(Arc::new(frame));
        window.1 += 1;
        let el = window.0.elapsed().as_secs_f64();
        let mut st = shared.stats.lock().unwrap();
        st.extract_ms = t.elapsed().as_secs_f64() * 1e3;
        if el > 0.5 {
            st.samples_per_sec = window.1 as f64 / el;
            window = (Instant::now(), 0);
        }
        drop(st);
        repaint();
    }
}

struct State {
    engine: Box<dyn Engine + Send>,
    setup: Setup,
    running: bool,
    forward: bool,
    hz: f64,
    speed: Option<f64>,
    max_points: usize,
    /// Rate limiting: phases run since `pace_start`.
    pace_start: Instant,
    paced: f64,
    /// Seconds per phase, smoothed.
    sec_per_phase: f64,
    trail: TrailSettings,
    every_phase: bool,
}

fn build(setup: &Setup) -> Result<Box<dyn Engine + Send>, String> {
    let lattice = seeds::by_name(&setup.seed, setup.dims, setup.density, setup.rng)
        .ok_or_else(|| format!("unknown seed {}", setup.seed))?;
    let mut e = make_engine(&setup.engine, setup.dims)?;
    e.upload(&lattice, 0);
    Ok(e)
}

fn run(setup: Setup, rx: Receiver<Cmd>, samples: SyncSender<Job>, shared: Arc<Shared>, repaint: Arc<dyn Fn() + Send + Sync>) {
    let engine = match build(&setup) {
        Ok(e) => e,
        Err(e) => {
            shared.stats.lock().unwrap().error = Some(e);
            repaint();
            // Fall back to the CPU so the window still works.
            build(&Setup { engine: "cpu".into(), ..setup.clone() }).expect("cpu engine")
        }
    };
    let mut s = State {
        engine,
        setup,
        running: false,
        forward: true,
        hz: 30.0,
        speed: None,
        max_points: 2_000_000,
        pace_start: Instant::now(),
        paced: 0.0,
        sec_per_phase: 1e-4,
        trail: NO_TRAIL,
        every_phase: false,
    };
    let mut dirty = true; // state changed since the last sample
    let mut next_sample = Instant::now();
    let mut window = (Instant::now(), 0u64, 0f64); // start, phases, busy seconds

    loop {
        // Commands: don't block while running.
        let first = if s.running {
            rx.try_recv().map_err(|e| matches!(e, mpsc::TryRecvError::Disconnected))
        } else {
            rx.recv_timeout(Duration::from_millis(50)).map_err(|e| e == RecvTimeoutError::Disconnected)
        };
        let mut cmds = vec![];
        match first {
            Ok(c) => cmds.push(c),
            Err(true) => return,
            Err(false) => {}
        }
        cmds.extend(rx.try_iter());
        for c in cmds {
            dirty |= apply(&mut s, c, &shared);
        }

        if s.running {
            // End the batch at the next sample deadline if it comes first.
            let until_sample = next_sample.saturating_duration_since(Instant::now()).as_secs_f64();
            let mut n = batch_size(&s).min(((until_sample / s.sec_per_phase.max(1e-7)) as u32).max(1));
            if s.every_phase {
                n = 1;
            }
            if let Some(rate) = s.speed {
                let allowed = rate * s.pace_start.elapsed().as_secs_f64() - s.paced;
                if allowed < 1.0 {
                    thread::sleep(Duration::from_secs_f64(((1.0 - allowed) / rate).min(0.005)));
                    n = 0;
                } else {
                    n = n.min(allowed as u32);
                }
            }
            if n > 0 {
                let t = Instant::now();
                s.engine.step(n, s.forward);
                s.engine.sync();
                let dt = t.elapsed().as_secs_f64();
                s.sec_per_phase = 0.8 * s.sec_per_phase + 0.2 * (dt / n as f64);
                s.paced += n as f64;
                window.1 += n as u64;
                window.2 += dt;
                dirty = true;
            }
            let el = window.0.elapsed().as_secs_f64();
            if el > 0.5 {
                let mut st = shared.stats.lock().unwrap();
                st.phases_per_sec = window.1 as f64 / el;
                st.ms_per_phase = if window.1 > 0 { window.2 * 1e3 / window.1 as f64 } else { 0.0 };
                window = (Instant::now(), 0, 0.0);
            }
        }

        {
            let mut st = shared.stats.lock().unwrap();
            st.clock = s.engine.clock() as i64;
            st.running = s.running;
            st.forward = s.forward;
            st.engine = s.engine.name();
            if !s.running {
                st.phases_per_sec = 0.0;
            }
        }

        let now = Instant::now();
        if dirty && s.every_phase {
            let job = Job { sample: s.engine.sample(), clock: s.engine.clock(), dims: s.engine.dims(), max_points: s.max_points, trail: s.trail };
            if samples.send(job).is_err() {
                return;
            }
            dirty = false;
        } else if dirty && now >= next_sample {
            let item = Job { sample: s.engine.sample(), clock: s.engine.clock(), dims: s.engine.dims(), max_points: s.max_points, trail: s.trail };
            match samples.try_send(item) {
                Ok(()) => {
                    dirty = false;
                    // Keep a steady cadence, but don't bank missed samples.
                    let interval = Duration::from_secs_f64(1.0 / s.hz);
                    next_sample = (next_sample + interval).max(now + interval / 2);
                }
                Err(TrySendError::Full(_)) => {} // display is behind; try again next batch
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

/// Phases per batch: about half a sample interval of work (at most 25 ms), so
/// samples land close to their due time and commands stay responsive.
fn batch_size(s: &State) -> u32 {
    let budget = (0.5 / s.hz).min(0.025);
    (budget / s.sec_per_phase.max(1e-7)).clamp(1.0, 1_000_000.0) as u32
}

/// Returns true if the lattice changed.
fn apply(s: &mut State, c: Cmd, shared: &Shared) -> bool {
    match c {
        Cmd::Run(r) => {
            s.running = r;
            s.pace_start = Instant::now();
            s.paced = 0.0;
            false
        }
        Cmd::Step(n) => {
            s.running = false;
            s.engine.step(n, s.forward);
            s.engine.sync();
            true
        }
        Cmd::Reverse => {
            s.forward = !s.forward;
            false
        }
        Cmd::Reset(setup) => {
            match build(&setup) {
                Ok(e) => {
                    s.engine = e;
                    s.setup = setup;
                    s.sec_per_phase = 1e-4;
                    shared.stats.lock().unwrap().error = None;
                }
                Err(e) => shared.stats.lock().unwrap().error = Some(e),
            }
            s.running = false;
            s.trail.epoch += 1;
            true
        }
        Cmd::SampleHz(h) => {
            s.hz = h.clamp(0.5, 240.0);
            false
        }
        Cmd::Speed(v) => {
            s.speed = v;
            s.pace_start = Instant::now();
            s.paced = 0.0;
            false
        }
        Cmd::MaxPoints(m) => {
            s.max_points = m;
            true
        }
        Cmd::Trail(mode, capacity) => {
            let next = TrailSettings { mode, capacity: capacity.max(1), epoch: s.trail.epoch + 1 };
            s.trail = next;
            true // resample so the trail starts now
        }
        Cmd::ClearTrail => {
            s.trail.epoch += 1;
            true
        }
        Cmd::EveryPhase(on) => {
            s.every_phase = on;
            false
        }
    }
}
