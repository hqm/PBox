//! CUDA engines (NVIDIA GPUs): `cuda` (one byte per cell, in place) and
//! `cuda-packed` (64 cells per word, double buffered). Kernels are compiled at
//! start-up with NVRTC for the GPU's own architecture.

use std::sync::Arc;

use cudarc::driver::sys::CUdevice_attribute;
use cudarc::driver::{CudaContext, CudaFunction, CudaSlice, CudaStream, LaunchConfig, PushKernelArg};
use cudarc::nvrtc::{compile_ptx_with_opts, CompileOptions};

use crate::packed::{pack, planes_for, unpack, Layout};
use crate::{phase_params, run_clocks, Dims, Engine, Lattice, PhaseParams};

enum Store {
    Bytes(CudaSlice<i8>),
    Packed { layout: Layout, cur: CudaSlice<u64>, next: CudaSlice<u64> },
}

pub struct CudaEngine {
    dims: Dims,
    clock: i32,
    gpu: String,
    stream: Arc<CudaStream>,
    /// Kernels for the XY, YZ and XZ planes.
    funcs: [CudaFunction; 3],
    store: Store,
}

pub fn source() -> String {
    include_str!("kernels/salt.cu")
        .replace("//@COMMON@", include_str!("kernels/salt_common.h"))
        .replace("//@PACKED@", include_str!("kernels/packed_common.h"))
        .replace("#ifndef SALT_NO_COMMON_INCLUDE", "#if 0")
}

fn err(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

fn plane_index(p: PhaseParams) -> usize {
    match (p.u, p.v) {
        (0, 1) => 0,
        (1, 2) => 1,
        _ => 2,
    }
}

impl CudaEngine {
    pub fn new(dims: Dims, packed: bool) -> Result<Self, String> {
        let ctx = CudaContext::new(0).map_err(err)?;
        let attr = |a| ctx.attribute(a).map_err(err);
        let major = attr(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR)?;
        let minor = attr(CUdevice_attribute::CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR)?;
        let arch: &'static str = Box::leak(format!("compute_{major}{minor}").into_boxed_str());
        let opts = CompileOptions { arch: Some(arch), options: vec!["-O3".into()], ..Default::default() };
        let ptx = compile_ptx_with_opts(source(), opts).map_err(err)?;
        let module = ctx.load_module(ptx).map_err(err)?;
        let f = |n: &str| module.load_function(n).map_err(err);
        let stream = ctx.default_stream();
        let (funcs, store) = if packed {
            let layout = Layout::new(dims, 1)?;
            let (cur, next) = (stream.alloc_zeros(1).map_err(err)?, stream.alloc_zeros(1).map_err(err)?);
            ([f("packed_xy")?, f("packed_yz")?, f("packed_xz")?], Store::Packed { layout, cur, next })
        } else {
            if dims.len() >= 1 << 31 {
                return Err("byte engine is limited to 2^31 cells; use cuda-packed".into());
            }
            let buf = stream.alloc_zeros::<i8>(dims.len()).map_err(err)?;
            ([f("salt_xy")?, f("salt_yz")?, f("salt_xz")?], Store::Bytes(buf))
        };
        let gpu = format!("{} sm_{major}{minor}", ctx.name().map_err(err)?);
        Ok(Self { dims, clock: 0, gpu, stream, funcs, store })
    }
}

impl Engine for CudaEngine {
    fn name(&self) -> String {
        match &self.store {
            Store::Bytes(_) => format!("cuda ({})", self.gpu),
            Store::Packed { layout, .. } => format!("cuda-packed ({}, {} planes)", self.gpu, layout.planes),
        }
    }
    fn dims(&self) -> Dims {
        self.dims
    }
    fn clock(&self) -> i32 {
        self.clock
    }
    fn upload(&mut self, lattice: &Lattice, clock: i32) {
        assert_eq!(lattice.dims, self.dims);
        match &mut self.store {
            Store::Bytes(buf) => self.stream.memcpy_htod(&lattice.cells, buf).expect("upload"),
            Store::Packed { layout, cur, next } => {
                *layout = Layout::new(self.dims, planes_for(lattice).expect("states")).unwrap();
                let words = pack(lattice, *layout);
                *cur = self.stream.clone_htod(&words).expect("upload");
                *next = self.stream.alloc_zeros(words.len()).expect("alloc");
            }
        }
        self.clock = clock;
    }
    fn download(&mut self) -> Lattice {
        match &self.store {
            Store::Bytes(buf) => Lattice { dims: self.dims, cells: self.stream.clone_dtoh(buf).expect("download") },
            Store::Packed { layout, cur, .. } => unpack(&self.stream.clone_dtoh(cur).expect("download"), *layout),
        }
    }
    fn sample(&mut self) -> crate::Sample {
        match &self.store {
            Store::Bytes(_) => crate::Sample::Bytes(self.download()),
            Store::Packed { layout, cur, .. } => {
                crate::Sample::Packed { layout: *layout, words: self.stream.clone_dtoh(cur).expect("download") }
            }
        }
    }
    fn step(&mut self, n: u32, forward: bool) {
        let d = self.dims;
        let (nx, ny, nz) = (d.x as i32, d.y as i32, d.z as i32);
        for c in run_clocks(&mut self.clock, n, forward) {
            let p = phase_params(c);
            let f = &self.funcs[plane_index(p)];
            let act = p.active_parity as i32;
            let mut b = self.stream.launch_builder(f);
            match &mut self.store {
                Store::Bytes(buf) => {
                    let block = (64u32, 4u32);
                    let cfg = LaunchConfig {
                        grid_dim: ((d.x / 2).div_ceil(block.0), d.y.div_ceil(block.1), d.z),
                        block_dim: (block.0, block.1, 1),
                        shared_mem_bytes: 0,
                    };
                    b.arg(buf).arg(&nx).arg(&ny).arg(&nz).arg(&act);
                    unsafe { b.launch(cfg) }.expect("launch");
                }
                Store::Packed { layout, cur, next } => {
                    let (nwx, planes) = (layout.nwx() as i32, layout.planes as i32);
                    let words = layout.plane_words() as u32;
                    let cfg = LaunchConfig { grid_dim: (words.div_ceil(256), 1, 1), block_dim: (256, 1, 1), shared_mem_bytes: 0 };
                    b.arg(&*cur).arg(&mut *next).arg(&nwx).arg(&ny).arg(&nz).arg(&act).arg(&planes);
                    unsafe { b.launch(cfg) }.expect("launch");
                    drop(b);
                    std::mem::swap(cur, next);
                }
            }
        }
    }
    fn sync(&mut self) {
        self.stream.synchronize().expect("sync");
    }
}
