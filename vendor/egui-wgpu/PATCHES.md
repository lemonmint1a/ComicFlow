# egui-wgpu fork patches

This directory is **egui-wgpu 0.37.0** with the small patch set below. It exists
only to expose HDR surface configuration and linear scRGB output to ComicFlow.
Keep it in sync with the eframe/egui version used by the workspace.

Upstream: <https://github.com/emilk/egui> (crate `egui-wgpu` 0.37.0)
Diff stat against the crates.io source: **4 files, +403 / -92**.

## Patch list

### `src/lib.rs`

- `SurfaceConfig`: new `format: Option<wgpu::TextureFormat>` and
  `color_space: wgpu::SurfaceColorSpace` fields (defaults keep SDR behaviour).
- `RenderState`: new `color_space`, `display_hdr_info`, and `hdr_probe_at`
  fields; `display_hdr_info()`, `update_display_hdr_info()`, and
  `refresh_display_hdr_info()` (1 s refresh after a successful probe, 30 s
  back-off when the display reports no HDR metadata, e.g. a disconnected RDP
  session).
- `RenderState::surface_format()` / `surface_color_space()` expose the live
  surface target after runtime reconfiguration; `target_format` / `color_space`
  remain the startup values.
- `select_surface_target()` is shared by startup and reconfiguration. It picks
  the requested HDR color space/format when the adapter advertises both, and
  otherwise falls back to egui's preferred SDR framebuffer.
- `Rgba16Float` (scRGB) targets disable dithering.

### `src/renderer.rs`

- New `hdr_sdr_white_scale` uniform member and
  `Renderer::set_hdr_sdr_white_scale()`; `1.0` leaves SDR output unchanged.
- `Rgba16Float` uses the linear framebuffer shader entry point (gamma-encoded
  egui colors are converted to linear).
- Pipeline creation is factored into `create_pipeline()`.
  `Renderer::set_output_color_format()` rebuilds only the pipeline when the
  swapchain changes between SDR and scRGB. Bind-group layouts and registered
  textures are kept, so a runtime mode switch does not drop page textures.
- `Renderer::texture_count()` for long-run leak diagnostics.

### `src/winit.rs`

- Pass the configured `color_space` through surface configuration.
- Re-select the format/color space on every reconfiguration and update the live
  `RenderState` target. A format change rebuilds the renderer pipeline before
  the next frame.
- MSAA/depth views are not recreated on a runtime format switch. ComicFlow uses
  `multisampling: 0`; re-enable MSAA only after recreating those views in
  `configure_surface`.
- On the root viewport, refresh display HDR info at most once per second while
  the window is focused. Unfocused windows (including a disconnected RDP
  session) are skipped so DXGI is not enumerated every frame.

### `src/egui.wgsl`

- `Locals` gains `hdr_sdr_white_scale`; the linear framebuffer shader multiplies
  output by it. This maps scRGB's 80-nit reference to the Windows SDR white
  level (typically ~203 nits, ≈2.5×).

`capture.rs`, `setup.rs`, `texture_copy.wgsl`, `Cargo.toml` (package metadata
aside) and `README.md` have no functional changes beyond this fork note.

## Upgrading egui/eframe

1. Bump the workspace `eframe`/`egui` version and the `[patch.crates-io]`
   `egui-wgpu` path stays the same.
2. Copy the new upstream `egui-wgpu` source into this directory.
3. Re-apply the hunks above. The reliable way to see them is:

   ```powershell
   $upstream = "$env:USERPROFILE\scoop\persist\rustup\.cargo\registry\src\
     index.crates.io-1949cf8c6b5b557f\egui-wgpu-<version>"
   git diff --no-index --stat "$upstream\src" vendor\egui-wgpu\src
   git diff --no-index "$upstream\src\lib.rs" vendor\egui-wgpu\src\lib.rs
   ```

4. `cargo check -p egui-wgpu` and run `cargo test --workspace`.
5. Verify on an HDR display: the app should log the selected surface color
   space/format and the HDR panel should report the expected headroom. Change
   Settings → HDR/RAW → HDR output from off to on/auto and confirm the log shows
   an `HDR surface request` followed by `HDR output path` without a restart.

## Why the patch lives in the tree

`Cargo.toml` uses `[patch.crates-io] egui-wgpu = { path = "vendor/egui-wgpu" }`.
The fork is compiled as a normal dependency; there is no runtime DLL and no
extra release artifact. Removing the patch would silently disable HDR output.
