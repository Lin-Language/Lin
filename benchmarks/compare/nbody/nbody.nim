# nbody.nim — floating-point numerics (Computer Language Benchmarks Game "n-body").
# Symplectic-integrator simulation of the Jovian planets + Sun over N timesteps.
# Bodies are 7 parallel [5]float64 arrays; every product is bound to a local BEFORE
# any add/subtract so the op sequence is bit-identical to the other languages.
# gcc contracts a*b+c into FMA by default under -march=native, which Rust/LLVM does
# not, so contraction is switched off to keep the float results identical.
# Prints "RESULT=<int>". RESULT = int(energy * 1e9), truncated toward zero.
# Parameters (identical across all languages): N=30000000, dt=0.01.
import std/math

{.passC: "-ffp-contract=off".}

const N = 30000000

type Vec5 = array[5, float64]

proc offsetMomentum(vx, vy, vz: var Vec5, mass: Vec5, solarMass: float64) =
  var px, py, pz = 0.0
  for i in 0 ..< 5:
    let mvx = vx[i] * mass[i]
    let mvy = vy[i] * mass[i]
    let mvz = vz[i] * mass[i]
    px += mvx
    py += mvy
    pz += mvz
  vx[0] = -px / solarMass
  vy[0] = -py / solarMass
  vz[0] = -pz / solarMass

proc advance(x, y, z, vx, vy, vz: var Vec5, mass: Vec5, dt: float64) {.inline.} =
  for i in 0 ..< 5:
    for j in (i + 1) ..< 5:
      let dx = x[i] - x[j]
      let dy = y[i] - y[j]
      let dz = z[i] - z[j]
      let sx = dx * dx
      let sy = dy * dy
      let sz = dz * dz
      let d2 = sx + sy + sz
      let dist = sqrt(d2)
      let d2dist = d2 * dist
      let mag = dt / d2dist
      let mj = mass[j] * mag
      let dxj = dx * mj
      let dyj = dy * mj
      let dzj = dz * mj
      vx[i] -= dxj
      vy[i] -= dyj
      vz[i] -= dzj
      let mi = mass[i] * mag
      let dxi = dx * mi
      let dyi = dy * mi
      let dzi = dz * mi
      vx[j] += dxi
      vy[j] += dyi
      vz[j] += dzi
  for k in 0 ..< 5:
    let px = dt * vx[k]
    let py = dt * vy[k]
    let pz = dt * vz[k]
    x[k] += px
    y[k] += py
    z[k] += pz

proc energy(x, y, z, vx, vy, vz, mass: Vec5): float64 =
  var e = 0.0
  for i in 0 ..< 5:
    let sx = vx[i] * vx[i]
    let sy = vy[i] * vy[i]
    let sz = vz[i] * vz[i]
    let v2 = sx + sy + sz
    let half = 0.5 * mass[i]
    let ke = half * v2
    e += ke
    for j in (i + 1) ..< 5:
      let dx = x[i] - x[j]
      let dy = y[i] - y[j]
      let dz = z[i] - z[j]
      let sxx = dx * dx
      let syy = dy * dy
      let szz = dz * dz
      let d2 = sxx + syy + szz
      let dist = sqrt(d2)
      let mm = mass[i] * mass[j]
      let pe = mm / dist
      e -= pe
  e

proc main() =
  let pi = 3.141592653589793
  let solarMass = 4.0 * pi * pi
  let dpy = 365.24

  var x: Vec5 = [0.0, 4.84143144246472090, 8.34336671824457987, 12.8943695621391310, 15.3796971148509165]
  var y: Vec5 = [0.0, -1.16032004402742839, 4.12479856412430479, -15.1111514016986312, -25.9193146099879641]
  var z: Vec5 = [0.0, -0.103622044471123109, -0.403523417114321381, -0.223307578892655734, 0.179258772950371181]
  var vx: Vec5 = [0.0, 0.00166007664274403694 * dpy, -0.00276742510726862411 * dpy, 0.00296460137564761618 * dpy, 0.00268067772490389322 * dpy]
  var vy: Vec5 = [0.0, 0.00769901118419740425 * dpy, 0.00499852801234917238 * dpy, 0.00237847173959480950 * dpy, 0.00162824170038242295 * dpy]
  var vz: Vec5 = [0.0, -0.0000690460016972063023 * dpy, 0.0000230417297573763929 * dpy, -0.0000296589568540237556 * dpy, -0.0000951592254519715870 * dpy]
  let mass: Vec5 = [solarMass, 0.000954791938424326609 * solarMass, 0.000285885980666130812 * solarMass, 0.0000436624404335156298 * solarMass, 0.000151394322145122131 * solarMass]

  offsetMomentum(vx, vy, vz, mass, solarMass)
  for _ in 0 ..< N:
    advance(x, y, z, vx, vy, vz, mass, 0.01)
  let e1 = energy(x, y, z, vx, vy, vz, mass)
  echo "RESULT=", int(e1 * 1000000000.0)

main()
