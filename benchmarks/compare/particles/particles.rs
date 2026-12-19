// particles.rs — Rust counterpart of particles.lin: the same arithmetic over four layouts.
// Usage: particles <vec|soa|box|boxshuf> <N> <FRAMES>
//   vec      Vec<Particle> in allocation order
//   soa      one Vec<f32> per field
//   box      Vec<Box<Particle>> in allocation order
//   boxshuf  Vec<Box<Particle>> shuffled with the permutation particles.lin uses
// stdout: RESULT=<int>; stderr: setup and frame-loop wall time in ms.
use std::time::Instant;

const DT: f32 = 0.125;
const BOUND: f32 = 100.0;
const BOUND2: f32 = 200.0;

#[derive(Clone)]
struct Particle {
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vy: f32,
    vz: f32,
}

fn next(s: i64) -> i64 {
    (s * 16807) % 2147483647
}

fn pos(s: i64) -> f32 {
    (s % 100) as i32 as f64 as f32
}

fn vel(s: i64) -> f32 {
    let raw = ((s % 2001) as i32 - 1000) as f64 as f32;
    raw * 0.01
}

#[inline(always)]
fn bounce(p: f32, v: f32) -> f32 {
    let d = v * DT;
    let s = p + d;
    if s < 0.0 {
        0.0 - s
    } else if s > BOUND {
        BOUND2 - s
    } else {
        s
    }
}

#[inline(always)]
fn flip(p: f32, v: f32) -> f32 {
    let d = v * DT;
    let s = p + d;
    if s < 0.0 || s > BOUND {
        0.0 - v
    } else {
        v
    }
}

#[inline(always)]
fn step(p: &mut Particle) {
    let nx = bounce(p.x, p.vx);
    let ny = bounce(p.y, p.vy);
    let nz = bounce(p.z, p.vz);
    let nvx = flip(p.x, p.vx);
    let nvy = flip(p.y, p.vy);
    let nvz = flip(p.z, p.vz);
    p.x = nx;
    p.y = ny;
    p.z = nz;
    p.vx = nvx;
    p.vy = nvy;
    p.vz = nvz;
}

fn q(v: f32) -> i64 {
    (v * 64.0) as i32 as i64
}

fn gen(n: usize) -> Vec<Particle> {
    let mut state = 2024i64;
    let mut ps = Vec::new();
    for _ in 0..n {
        let s1 = next(state);
        let s2 = next(s1);
        let s3 = next(s2);
        let s4 = next(s3);
        let s5 = next(s4);
        let s6 = next(s5);
        state = s6;
        ps.push(Particle { x: pos(s1), y: pos(s2), z: pos(s3), vx: vel(s4), vy: vel(s5), vz: vel(s6) });
    }
    ps
}

fn shuffle<T>(ps: &mut [T]) {
    let mut state = 99i64;
    for k in 1..ps.len() {
        let i = ps.len() - k;
        state = next(state);
        let j = (state % (i as i64 + 1)) as usize;
        ps.swap(i, j);
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode = a[1].as_str();
    let n: usize = a[2].parse().unwrap();
    let frames: usize = a[3].parse().unwrap();
    let t0 = Instant::now();
    let mut total = 0i64;
    match mode {
        "soa" => {
            let ps = gen(n);
            let mut x: Vec<f32> = ps.iter().map(|p| p.x).collect();
            let mut y: Vec<f32> = ps.iter().map(|p| p.y).collect();
            let mut z: Vec<f32> = ps.iter().map(|p| p.z).collect();
            let mut vx: Vec<f32> = ps.iter().map(|p| p.vx).collect();
            let mut vy: Vec<f32> = ps.iter().map(|p| p.vy).collect();
            let mut vz: Vec<f32> = ps.iter().map(|p| p.vz).collect();
            drop(ps);
            eprintln!("setup_ms={}", t0.elapsed().as_millis());
            let t1 = Instant::now();
            for _ in 0..frames {
                for i in 0..n {
                    let nx = bounce(x[i], vx[i]);
                    let ny = bounce(y[i], vy[i]);
                    let nz = bounce(z[i], vz[i]);
                    let nvx = flip(x[i], vx[i]);
                    let nvy = flip(y[i], vy[i]);
                    let nvz = flip(z[i], vz[i]);
                    x[i] = nx;
                    y[i] = ny;
                    z[i] = nz;
                    vx[i] = nvx;
                    vy[i] = nvy;
                    vz[i] = nvz;
                }
            }
            eprintln!("frame_ms={}", t1.elapsed().as_millis());
            for i in 0..n {
                total += q(x[i]) + q(y[i]) + q(z[i]) + q(vx[i]) + q(vy[i]) + q(vz[i]);
            }
        }
        "vec" => {
            let mut ps = gen(n);
            eprintln!("setup_ms={}", t0.elapsed().as_millis());
            let t1 = Instant::now();
            for _ in 0..frames {
                for p in ps.iter_mut() {
                    step(p);
                }
            }
            eprintln!("frame_ms={}", t1.elapsed().as_millis());
            for p in &ps {
                total += q(p.x) + q(p.y) + q(p.z) + q(p.vx) + q(p.vy) + q(p.vz);
            }
        }
        _ => {
            let mut ps: Vec<Box<Particle>> = gen(n).into_iter().map(Box::new).collect();
            if mode == "boxshuf" {
                shuffle(&mut ps);
            }
            eprintln!("setup_ms={}", t0.elapsed().as_millis());
            let t1 = Instant::now();
            for _ in 0..frames {
                for p in ps.iter_mut() {
                    step(p);
                }
            }
            eprintln!("frame_ms={}", t1.elapsed().as_millis());
            for p in &ps {
                total += q(p.x) + q(p.y) + q(p.z) + q(p.vx) + q(p.vy) + q(p.vz);
            }
        }
    }
    println!("RESULT={}", total);
}
