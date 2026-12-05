//! Occupied cells as a point list for display, subsampled evenly to a budget.

use rayon::prelude::*;

use crate::{Dims, Sample};

/// One cell, in centred coordinates (`-L/2+1 ..= L/2` per axis), ready for a
/// vertex buffer of four `i16`s.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i16,
    pub y: i16,
    pub z: i16,
    pub state: i16,
}

pub struct Points {
    pub points: Vec<Point>,
    /// Occupied cells in the sample (may exceed `points.len()`).
    pub population: usize,
    /// One point kept per `stride` occupied cells.
    pub stride: usize,
}

fn centre(v: u32, n: u32) -> i16 {
    (if v > n / 2 { v as i32 - n as i32 } else { v as i32 }) as i16
}

/// Extract up to `max` points. Keeps every `stride`-th occupied cell in index
/// order, so a subsampled view stays spatially uniform.
pub fn extract(sample: &Sample, max: usize) -> Points {
    match sample {
        Sample::Bytes(l) => {
            let d = l.dims;
            let slab = d.x as usize * d.y as usize;
            let slabs: Vec<&[i8]> = l.cells.chunks(slab).collect();
            let counts: Vec<usize> = slabs.par_iter().map(|s| s.iter().filter(|&&c| c != 0).count()).collect();
            gather(d, &counts, max, |z, keep, out| {
                let mut seen = 0;
                for (i, &c) in slabs[z].iter().enumerate() {
                    if c != 0 {
                        if keep(seen) {
                            let (x, y) = ((i % d.x as usize) as u32, (i / d.x as usize) as u32);
                            out.push(Point { x: centre(x, d.x), y: centre(y, d.y), z: centre(z as u32, d.z), state: c as i16 });
                        }
                        seen += 1;
                    }
                }
            })
        }
        Sample::Packed { layout, words } => {
            let d = layout.dims;
            let (nwx, pw) = (layout.nwx(), layout.plane_words());
            let slab = nwx * d.y as usize;
            let occ = &words[..pw];
            let counts: Vec<usize> = occ
                .par_chunks(slab)
                .map(|s| s.iter().map(|w| w.count_ones() as usize).sum())
                .collect();
            gather(d, &counts, max, |z, keep, out| {
                let mut seen = 0;
                for (j, &w0) in occ[z * slab..(z + 1) * slab].iter().enumerate() {
                    let mut w = w0;
                    while w != 0 {
                        let bit = w.trailing_zeros() as usize;
                        w &= w - 1;
                        if keep(seen) {
                            let word = z * slab + j;
                            let x = ((j % nwx) * 64 + bit) as u32;
                            let y = (j / nwx) as u32;
                            let state = state_of(words, pw, layout.planes, word, bit);
                            out.push(Point { x: centre(x, d.x), y: centre(y, d.y), z: centre(z as u32, d.z), state });
                        }
                        seen += 1;
                    }
                }
            })
        }
    }
}

fn state_of(words: &[u64], pw: usize, planes: usize, word: usize, bit: usize) -> i16 {
    if planes == 1 {
        return 1;
    }
    let neg = (words[pw + word] >> bit) & 1 == 1;
    let mut mag = 0i16;
    for p in 2..planes {
        mag |= (((words[p * pw + word] >> bit) & 1) as i16) << (p - 2);
    }
    if neg {
        -(mag + 1)
    } else {
        mag + 1
    }
}

/// Run `emit(z, keep, out)` per z-slab in parallel; `keep(local_index)` says
/// whether that slab's n-th occupied cell is in the global every-`stride` set.
fn gather<F>(d: Dims, counts: &[usize], max: usize, emit: F) -> Points
where
    F: Fn(usize, &dyn Fn(usize) -> bool, &mut Vec<Point>) + Sync,
{
    let population: usize = counts.iter().sum();
    let stride = population.div_ceil(max.max(1)).max(1);
    let mut starts = Vec::with_capacity(counts.len());
    let mut acc = 0;
    for &c in counts {
        starts.push(acc);
        acc += c;
    }
    let parts: Vec<Vec<Point>> = (0..d.z as usize)
        .into_par_iter()
        .map(|z| {
            let start = starts[z];
            let mut out = Vec::with_capacity(counts[z] / stride + 1);
            if counts[z] > 0 {
                emit(z, &|n| (start + n) % stride == 0, &mut out);
            }
            out
        })
        .collect();
    Points { points: parts.concat(), population, stride }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{packed, seeds};

    #[test]
    fn packed_and_bytes_agree() {
        let l = seeds::random(Dims::new(128, 24, 16), 0.2, true, 3);
        let layout = packed::Layout::new(l.dims, packed::planes_for(&l).unwrap()).unwrap();
        let a = extract(&Sample::Packed { layout, words: packed::pack(&l, layout) }, usize::MAX);
        let b = extract(&Sample::Bytes(l.clone()), usize::MAX);
        assert_eq!(a.population, l.population());
        assert_eq!(a.points, b.points);
        let c = extract(&Sample::Bytes(l), 1000);
        assert!(c.points.len() <= 1000 && c.points.len() > 900, "{}", c.points.len());
    }
}
