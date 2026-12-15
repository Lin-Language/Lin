# vulkan_game — Glowdrift, a small 3D game in Lin rendered with Vulkan through SDL3

![screenshot](screenshot.png)

Steer a craft around a walled arena, touch the glowing orbs to score, and dodge the drifting
blocks (each hit costs one of three lives). Lives show as red pips top-left, points as gold pips
top-right (one per point, wrapping every 40).

Everything interesting is Lin: the game rules, vector/matrix maths, procedural meshes (cube,
sphere, checkerboard ground, the craft), the chase camera, the frame loop and the pixel checks.
Vulkan and SDL3 are reached through `import foreign`; a small C shim does the Vulkan struct
plumbing that Lin's FFI cannot express (struct-by-value, arrays of structs, function-pointer
loading).

## Controls

| Key | Action |
| --- | --- |
| Left / A | turn left |
| Right / D | turn right |
| Up / W | thrust |
| Down / S | brake / reverse (half power) |
| Esc, or close the window | quit |

## Run it

Run from any directory (the libraries and shaders are found relative to the source files).

```bash
cargo build --workspace
# play, with a display and a Vulkan driver:
cargo run -p lin -- run examples/vulkan_game/main.lin
# headless: a scripted pilot plays N frames offscreen, the pixels are checked, a PNG is written
cargo run -p lin -- run examples/vulkan_game/main.lin -- --headless --frames 180 --screenshot /tmp/glowdrift.png
```

Headless options: `--headless`, `--frames N` (default 180), `--screenshot PATH`. The process exits
0 when every pixel check passes, 1 if one fails, and 3 if no Vulkan driver is available.

The headless run asserts, on the read-back RGBA image: the exact sky clear colour at the corner, that
lit green ground covers a good share of the view, that the craft is drawn at the pixel the Lin
camera maths projects it to (not sky, not ground), and that the HUD life/score pips are drawn.

Pure logic has ordinary unit tests (no GPU needed): `cargo run -p lin -- test examples/vulkan_game/`.
The headless render is covered by the Rust integration test `test_vulkan_game_headless`
(`cargo test -p lin --test integration vulkan_game`), which skips itself when there is no Vulkan
loader or the binary exits 3.

## Layout

| File | Role |
| --- | --- |
| `main.lin` | options, window + renderer setup, headless run and interactive frame loop |
| `game.lin` | pure game state and `step` (ship physics, orbs, drifters, collisions, lives), scripted `autopilot` |
| `scene.lin` | uploads meshes, chase camera, draws arena/orbs/drifters/craft/HUD |
| `mesh.lin`, `vec3.lin`, `mat4.lin` | procedural meshes, vectors, 4x4 matrices (Vulkan clip space) |
| `renderer.lin` | Lin wrapper over the shim: pokes meshes/matrices as float32, peeks pixels back |
| `sdl.lin` | window, event queue and keyboard via SDL3 |
| `checks.lin` | the headless pixel assertions |
| `cli.lin` | command-line parsing |
| `clib/vkshim.c`, `clib/build.sh` | the C shim (instance/device, offscreen colour+depth target, pipeline, swapchain blit, PNG writer) and its build script |
| `shaders/scene.{vert,frag}` + `.spv` | GLSL and the committed SPIR-V |
| `libs/` | vendored `libSDL3.so` (3.4.10, with Vulkan) + soname chain, and the built `libvkshim.so` |

## How rendering works

The shim always renders into an offscreen RGBA colour image with a depth buffer and copies it into
a host-visible buffer each frame, which is what headless runs read pixels from. If SDL gives the
window a Vulkan surface (a real display), the same image is also blitted to the swapchain and
presented. SDL's `offscreen` video driver, used in headless mode, cannot supply a surface on
Mesa 22.3 (no `VK_EXT_headless_surface`), so the shim falls back to the offscreen target alone and
says so on stderr; that message is expected.

Vertices are 10 floats (position, normal, colour, emissive). Per draw call the game pushes a
model-view-projection and model matrix (push constants); the light and ambient colour are a small
uniform buffer. Lighting is a single directional light plus ambient, with emissive surfaces (orbs,
HUD pips) shown at their own colour.

## Dependencies

Runtime for rendering: a Vulkan loader (`libvulkan.so.1`) and a driver. On a machine with no GPU
use Mesa's software driver, lavapipe. Linux x86-64 only (the vendored libraries are Linux ELFs).

To rebuild things from source you additionally need `glslc`, a C compiler, the Vulkan headers and
cmake. System packages installed (Debian 12) while building this example:

```
sudo apt-get install -y libvulkan-dev vulkan-tools mesa-vulkan-drivers glslc glslang-tools spirv-tools cmake
# only to verify the on-screen (swapchain) path under a virtual display; not needed otherwise:
sudo apt-get install -y xvfb xdotool x11-apps imagemagick libx11-dev libxext-dev libxcursor-dev libxi-dev libxfixes-dev libxrandr-dev libxss-dev libxkbcommon-dev
```

`libvulkan-dev` provides the headers and loader, `mesa-vulkan-drivers` provides lavapipe
(`libvulkan_lvp.so`), `glslc` compiles the shaders, `vulkan-tools` is only for diagnostics.

### Rebuilding the artefacts

```bash
# shaders (the .spv files are committed, so this is only needed after editing the GLSL)
glslc examples/vulkan_game/shaders/scene.vert -o examples/vulkan_game/shaders/scene.vert.spv
glslc examples/vulkan_game/shaders/scene.frag -o examples/vulkan_game/shaders/scene.frag.spv

# libSDL3 3.4.10 with Vulkan, headless-friendly (no X11/Wayland); Debian 12 has no SDL3 package
curl -L https://github.com/libsdl-org/SDL/releases/download/release-3.4.10/SDL3-3.4.10.tar.gz | tar xz
cmake -S SDL3-3.4.10 -B build -DCMAKE_BUILD_TYPE=Release -DSDL_SHARED=ON -DSDL_STATIC=OFF \
  -DSDL_TEST_LIBRARY=OFF -DSDL_UNIX_CONSOLE_BUILD=ON -DSDL_X11=OFF -DSDL_WAYLAND=OFF \
  -DSDL_OPENGL=OFF -DSDL_OPENGLES=OFF -DSDL_VULKAN=ON -DSDL_ALSA=OFF -DSDL_PULSEAUDIO=OFF -DSDL_PIPEWIRE=OFF
cmake --build build -j
cp -a build/libSDL3.so* examples/vulkan_game/libs/

# the shim (needs the SDL3 headers from the tarball)
examples/vulkan_game/clib/build.sh SDL3-3.4.10/include
```

### Playing on a real display

The vendored libSDL3 is built without X11/Wayland so it works in headless environments. To open a
window, replace `libs/libSDL3.so.0.4.10` with an SDL3 3.4.x build that has your windowing system
enabled (configure without `-DSDL_X11=OFF -DSDL_WAYLAND=OFF`, or drop in your distribution's
`libSDL3.so.0`); the binary only needs a library with that soname in `libs/`.

The swapchain/presentation path and keyboard input were verified here against an SDL3 3.4.10 build
with X11 under Xvfb with lavapipe (`LD_LIBRARY_PATH=<x11 build dir> SDL_VIDEODRIVER=x11`); they were
not run on a GPU.
