# egui-wgpu

[![Latest version](https://img.shields.io/crates/v/egui-wgpu.svg)](https://crates.io/crates/egui-wgpu)
[![Documentation](https://docs.rs/egui-wgpu/badge.svg)](https://docs.rs/egui-wgpu)
![MIT](https://img.shields.io/badge/license-MIT-blue.svg)
![Apache](https://img.shields.io/badge/license-Apache-blue.svg)

> **ComicFlow fork**: This is egui-wgpu 0.37.0 with a small patch that exposes
> `SurfaceConfig::{format, color_space}` and `RenderState::{color_space,
> display_hdr_info}` so ComicFlow can present linear scRGB HDR surfaces.
> The `Rgba16Float` render target uses egui's linear framebuffer shader and
> disables 8-bit dithering. Keep it in sync with eframe/egui upgrades.

This crates provides bindings between [`egui`](https://github.com/emilk/egui) and [wgpu](https://crates.io/crates/wgpu).

This was originally hosted at https://github.com/hasenbanck/egui_wgpu_backend
