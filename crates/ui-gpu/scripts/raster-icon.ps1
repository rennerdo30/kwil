# Rasterize the Kwil icon at 128x128 RGBA (straight alpha); no runtime SVG/image dependency.
# Prefer assets/logo/kwil-icon-1024.png (used by macOS packaging) when regenerating kwil.ico + icon.rgba.
param(
    [string]$ToolRoot = ('E:/Development/_cache/kwil-icon-tool-' + [Guid]::NewGuid()),
    [int]$Size = 128
)
$ErrorActionPreference='Stop'
$repo=(Resolve-Path "$PSScriptRoot/../../..").Path
New-Item -ItemType Directory -Path "$ToolRoot/src" -Force | Out-Null
@'
[package]
name = "kwil-icon-raster"
version = "0.0.0"
edition = "2024"
[dependencies]
resvg = { version = "=0.48.1", default-features = false }
[workspace]
'@ | Set-Content "$ToolRoot/Cargo.toml"
@'
fn main() {
    let args:Vec<_>=std::env::args().collect();
    let size:u32=args[3].parse().unwrap();
    let data=std::fs::read(&args[1]).unwrap();
    let tree=resvg::usvg::Tree::from_data(&data,&resvg::usvg::Options::default()).unwrap();
    let mut pixels=resvg::tiny_skia::Pixmap::new(size,size).unwrap();
    let scale=size as f32/512.;
    resvg::render(&tree,resvg::tiny_skia::Transform::from_scale(scale,scale),&mut pixels.as_mut());
    let mut rgba=pixels.data().to_vec();
    for p in rgba.chunks_exact_mut(4) {let a=p[3] as u32;if a>0{for c in &mut p[..3] {*c=((*c as u32*255+a/2)/a).min(255) as u8;}}}
    std::fs::write(&args[2],rgba).unwrap();
}
'@ | Set-Content "$ToolRoot/src/main.rs"
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR='E:/Development/_cache/ct/slot-2' }
cargo run --manifest-path "$ToolRoot/Cargo.toml" --offline -j 4 -- "$repo/assets/logo/kwil-icon.svg" "$repo/crates/ui-gpu/src/icon.rgba" "$Size"
if ($LASTEXITCODE -ne 0) { throw 'Icon rasterization failed' }
