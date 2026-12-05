//! salt: run, verify and benchmark the Busy Box engines.
//!
//!   salt verify [--size 64] [--seed random] [--density 0.08] [--steps 120] [--engines ref,cpu,metal,cuda]
//!   salt bench  [--size 512] [--seed random] [--density 0.08] [--steps 600] [--engine metal]
//!   salt run    [--size 200] [--seed rule2] [--steps 600] [--engine cpu] [--dump cells.csv]

use std::collections::HashMap;
use std::time::Instant;

use salt_gpu::{cpu::Cpu, reference::Reference, seeds, Dims, Engine, Lattice};

fn make_engine(name: &str, dims: Dims) -> Result<Box<dyn Engine>, String> {
    match name {
        "ref" => Ok(Box::new(Reference::new(dims))),
        "cpu" => Ok(Box::new(Cpu::new(dims))),
        "cpu-packed" => Ok(Box::new(salt_gpu::packed::PackedCpu::new(dims)?)),
        #[cfg(target_os = "macos")]
        "metal" => Ok(Box::new(salt_gpu::metal::MetalEngine::new(dims, false)?)),
        #[cfg(target_os = "macos")]
        "metal-packed" => Ok(Box::new(salt_gpu::metal::MetalEngine::new(dims, true)?)),
        #[cfg(feature = "cuda")]
        "cuda" => Ok(Box::new(salt_gpu::cuda::CudaEngine::new(dims, false)?)),
        #[cfg(feature = "cuda")]
        "cuda-packed" => Ok(Box::new(salt_gpu::cuda::CudaEngine::new(dims, true)?)),
        other => Err(format!("engine '{other}' is not available in this build")),
    }
}

fn default_gpu() -> &'static str {
    if cfg!(feature = "cuda") {
        "cuda-packed"
    } else if cfg!(target_os = "macos") {
        "metal-packed"
    } else {
        "cpu"
    }
}

struct Args {
    cmd: String,
    opts: HashMap<String, String>,
}

impl Args {
    fn parse() -> Self {
        let mut it = std::env::args().skip(1);
        let cmd = it.next().unwrap_or_else(|| "help".into());
        let mut opts = HashMap::new();
        while let Some(k) = it.next() {
            let k = k.trim_start_matches("--").to_string();
            let v = it.next().unwrap_or_default();
            opts.insert(k, v);
        }
        Self { cmd, opts }
    }
    fn get<T: std::str::FromStr>(&self, k: &str, default: T) -> T {
        self.opts.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    fn str(&self, k: &str, default: &str) -> String {
        self.opts.get(k).cloned().unwrap_or_else(|| default.into())
    }
}

fn dims_of(a: &Args, default: u32) -> Dims {
    let n = a.get("size", default);
    Dims::new(a.get("nx", n), a.get("ny", n), a.get("nz", n))
}

fn seed_of(a: &Args, dims: Dims, default: &str) -> Lattice {
    let name = a.str("seed", default);
    seeds::by_name(&name, dims, a.get("density", 0.08), a.get("rng", 1u64))
        .unwrap_or_else(|| panic!("unknown seed '{name}' (rule1 rule2 rule5 lattice random random2)"))
}

fn main() {
    let a = Args::parse();
    let r = match a.cmd.as_str() {
        "verify" => verify(&a),
        "bench" => bench(&a),
        "run" => run(&a),
        "source" => source(&a),
        _ => {
            eprintln!("{}", include_str!("salt.rs").lines().skip(2).take(4).map(|l| &l[3..]).collect::<Vec<_>>().join("\n"));
            Ok(())
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// Every engine must match the reference after each chunk of phases, and
/// running backwards must restore the seed exactly.
fn verify(a: &Args) -> Result<(), String> {
    let dims = dims_of(a, 64);
    let steps: u32 = a.get("steps", 120);
    let chunk: u32 = a.get("chunk", 1);
    let seed = seed_of(a, dims, "random");
    let all = format!("ref,cpu,cpu-packed,{},{}", default_gpu().trim_end_matches("-packed"), default_gpu());
    let names = a.str("engines", &all);
    let mut engines = names.split(',').map(|n| make_engine(n, dims)).collect::<Result<Vec<_>, _>>()?;
    for e in engines.iter_mut() {
        e.upload(&seed, 0);
    }
    println!("{} cells, population {}, {} phases", dims.len(), seed.population(), steps);

    let mut done = 0;
    while done < steps {
        let k = chunk.min(steps - done);
        for e in engines.iter_mut() {
            e.step(k, true);
        }
        done += k;
        let base = engines[0].download();
        for e in engines.iter_mut().skip(1) {
            let l = e.download();
            if l != base {
                let diff = l.cells.iter().zip(&base.cells).filter(|(x, y)| x != y).count();
                return Err(format!("{} differs from {} after {done} phases ({diff} cells)", e.name(), engines[0].name()));
            }
        }
    }
    let after = engines[0].download();
    let moved = after.cells.iter().zip(&seed.cells).filter(|(x, y)| x != y).count();
    println!("all {} engines agree after {steps} phases ({moved} cells differ from the seed)", engines.len());
    if after.population() != seed.population() {
        return Err("population changed".into());
    }

    for e in engines.iter_mut() {
        e.step(steps, false);
        if e.download() != seed || e.clock() != 0 {
            return Err(format!("{}: running backwards did not restore the seed", e.name()));
        }
    }
    println!("running backwards {steps} phases restores the seed on every engine");
    Ok(())
}

fn bench(a: &Args) -> Result<(), String> {
    let dims = dims_of(a, 256);
    let steps: u32 = a.get("steps", 600);
    let seed = seed_of(a, dims, "random");
    let mut e = make_engine(&a.str("engine", default_gpu()), dims)?;
    e.upload(&seed, 0);
    let warm = steps.min(12);
    e.step(warm, true);
    e.sync();
    let t = Instant::now();
    e.step(steps, true);
    e.sync();
    let secs = t.elapsed().as_secs_f64();
    let cells = dims.len() as f64 * steps as f64;
    println!(
        "{}: {}x{}x{} density {:.3}, {steps} phases in {:.3} s: {:.2} ms/phase, {:.2} Gcell-phases/s",
        e.name(),
        dims.x,
        dims.y,
        dims.z,
        seed.population() as f64 / dims.len() as f64,
        secs,
        secs * 1e3 / steps as f64,
        cells / secs / 1e9
    );
    let l = e.download();
    println!("population {} (seed {}), checksum {:016x}", l.population(), seed.population(), l.checksum());
    Ok(())
}

fn run(a: &Args) -> Result<(), String> {
    let dims = dims_of(a, 200);
    let steps: u32 = a.get("steps", 600);
    let seed = seed_of(a, dims, "rule2");
    let mut e = make_engine(&a.str("engine", default_gpu()), dims)?;
    e.upload(&seed, 0);
    let t = Instant::now();
    e.step(steps, a.str("dir", "fwd") != "back");
    let l = e.download();
    println!("{}: clock {} in {:.3} s, population {}, checksum {:016x}", e.name(), e.clock(), t.elapsed().as_secs_f64(), l.population(), l.checksum());
    if let Some(path) = a.opts.get("save") {
        // Raw lattice: x-fastest bytes, for the nvcc harness (tests/cuda_harness.cu).
        let bytes: Vec<u8> = l.cells.iter().map(|&c| c as u8).collect();
        std::fs::write(path, bytes).map_err(|e| e.to_string())?;
        println!("wrote {path}");
    }
    if let Some(path) = a.opts.get("dump") {
        let mut s = String::from("x,y,z,state\n");
        for (x, y, z, st) in l.occupied() {
            s += &format!("{x},{y},{z},{st}\n");
        }
        std::fs::write(path, s).map_err(|e| e.to_string())?;
        println!("wrote {path}");
    }
    Ok(())
}

/// Print the assembled kernel source the GPU engine compiles at start-up.
fn source(a: &Args) -> Result<(), String> {
    let _ = a;
    #[cfg(target_os = "macos")]
    if std::env::args().nth(2).as_deref() == Some("metal") {
        print!("{}", salt_gpu::metal::source());
        return Ok(());
    }
    print!("{}", include_str!("../kernels/salt.cu")
        .replace("//@COMMON@", include_str!("../kernels/salt_common.h"))
        .replace("//@PACKED@", include_str!("../kernels/packed_common.h"))
        .replace("#ifndef SALT_NO_COMMON_INCLUDE", "#if 0"));
    Ok(())
}
