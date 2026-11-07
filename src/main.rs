// House style for dense geometry / GPU code: index loops over parallel arrays, wide helper
// signatures and tuple types are deliberate; clippy's alternatives are not clearer here.
#![allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::needless_range_loop,
    clippy::field_reassign_with_default,
    clippy::large_enum_variant,
    clippy::chunks_exact_to_as_chunks
)]
#![recursion_limit = "256"]
//! Dürer – Minecraft Java (1.18+) → OpenUSD exporter.

mod anvil;
mod assets;
mod bentity;
mod biome;
mod entity;
mod export;
mod font;
mod greedy;
mod light;
mod lod;
mod mesh;
mod model;
mod nbt;
mod registry;
mod splat;
mod textures;
mod usd;
mod vcache;
mod world;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "duerer", version, about = "Export Minecraft Java worlds (1.18+) to OpenUSD")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Export a world (or part of it) to a USD stage.
    Export {
        /// World folder (contains level.dat)
        world: PathBuf,
        /// Output folder (world.usda is written here)
        #[arg(long)]
        out: PathBuf,
        /// Resource pack (zip or folder). Repeatable; first has highest priority.
        #[arg(long = "resourcepack")]
        resourcepacks: Vec<PathBuf>,
        /// Block-coordinate box x1,z1,x2,z2 (inclusive). Example: --region=-256,-160,-193,-97
        #[arg(long, allow_hyphen_values = true)]
        region: Option<String>,
        /// overworld | the_nether | the_end | namespace:id
        #[arg(long, default_value = "overworld")]
        dimension: String,
        /// Worker threads (default: all cores)
        #[arg(long)]
        threads: Option<usize>,
        /// Client jar for vanilla models/textures (default: auto-detect from world version)
        #[arg(long)]
        client_jar: Option<PathBuf>,
        /// Ignore all assets and export flat-coloured cubes
        #[arg(long)]
        no_textures: bool,
        /// Keep faces in caves that cannot be seen from the sky
        #[arg(long)]
        no_cave_cull: bool,
        /// Leave the sides of a --region export open (v0.1.0 behaviour) instead of capping them
        /// with cross-section walls and a bedrock floor
        #[arg(long)]
        open_edges: bool,
        /// Water opacity in the UsdPreviewSurface (Blender 5 turns 1-opacity into transmission)
        #[arg(long, default_value_t = 0.85)]
        water_opacity: f32,
        /// Chunk layer format: usdc (binary, default) or usda (text)
        #[arg(long, default_value = "usdc", value_parser = ["usdc", "usda"])]
        format: String,
        /// Disable greedy meshing (one quad per block face, v0.1.2 behaviour)
        #[arg(long)]
        no_greedy: bool,
        /// Disable biome tints (grass, leaves, water use fixed plains colours)
        #[arg(long)]
        no_biome_tint: bool,
        /// Biome blend radius in blocks (game default 2 = 5x5; 0 = hard biome borders)
        #[arg(long, default_value_t = 2)]
        biome_blend: i32,
        /// Tint colour quantisation step per channel (bigger = fewer materials)
        #[arg(long, default_value_t = 8)]
        tint_step: u8,
        /// Emission strength of a light-level-15 full-bright surface (glowstone). Small sources
        /// (torches) are boosted by their small glowing area.
        #[arg(long, default_value_t = 4.0)]
        light_strength: f32,
        /// No emissive materials for light-emitting blocks
        #[arg(long)]
        no_emission: bool,
        /// Write LOD variants per chunk (lod1/lod2/lod3 = 2x/4x/8x blocks per cell) and a
        /// distance-based selection layer (lod_selection.usda)
        #[arg(long)]
        lod: bool,
        /// Centre for the LOD distances, block x,z (default: centre of --region)
        #[arg(long, allow_hyphen_values = true)]
        lod_center: Option<String>,
        /// Camera distances in blocks where lod1, lod2, lod3 start (UsdLod heuristic thresholds and
        /// the static selection around --lod-center)
        #[arg(long, default_value = "256,512,1024")]
        lod_distances: String,
        /// Do not treat the tile border as an opening when flood-filling caves (more aggressive culling)
        #[arg(long)]
        no_wall_seeds: bool,
        /// Nearest-neighbour upscale factor for written textures (keeps pixels crisp in renderers that filter linearly)
        #[arg(long, default_value_t = 1)]
        texture_scale: u32,
        /// Also write the real-time viewer cache (<out>/viewer_cache, for `viewer`). Implies --lod.
        #[arg(long)]
        viewer_cache: bool,
        /// Write only the viewer cache (no USD layers). Implies --viewer-cache.
        #[arg(long)]
        cache_only: bool,
        /// Hybrid LODs: coarse levels re-voxelise only the bulk; leaves, plants, glass, panes, fences,
        /// torches … become Gaussian splats (DetailSplats, ParticleField3DGaussianSplat) in each coarse
        /// LOD item. Implies --lod. Not combinable with --viewer-cache yet.
        #[arg(long)]
        lod_splats: bool,
        /// Ignore LabPBR maps (`<texture>_n.png` normal/AO/height, `<texture>_s.png` smoothness/metal/
        /// emission) in resource packs. By default they become normal + occlusion/roughness/metallic
        /// textures and emission.
        #[arg(long)]
        no_pbr: bool,
        /// Emission strength for texels a resource pack marks as emissive on blocks that emit no light
        /// in the game (e.g. redstone ore, amethyst); 0 = off
        #[arg(long, default_value_t = 1.0)]
        pbr_emission: f32,
    },
    /// Print world version, dimensions and region extents.
    Info { world: PathBuf },
}

fn parse_clip(s: &str) -> Result<mesh::Clip> {
    let v: Vec<i32> = s.split(',').map(|p| p.trim().parse::<i32>()).collect::<Result<_, _>>()?;
    if v.len() != 4 {
        bail!("--region needs x1,z1,x2,z2");
    }
    Ok(mesh::Clip { x1: v[0].min(v[2]), z1: v[1].min(v[3]), x2: v[0].max(v[2]), z2: v[1].max(v[3]) })
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Info { world } => {
            let i = world::read_world_info(&world)?;
            println!("level name:   {}", i.level_name.unwrap_or_default());
            println!("version:      {}", i.version_name.clone().unwrap_or_default());
            println!("data version: {}", i.data_version.unwrap_or(0));
            for d in world::list_dimensions(&world) {
                let dir = world::region_dir(&world, &d)?;
                let r = world::list_regions(&dir)?;
                let (x0, x1) = (r.iter().map(|r| r.0).min().unwrap_or(0), r.iter().map(|r| r.0).max().unwrap_or(0));
                let (z0, z1) = (r.iter().map(|r| r.1).min().unwrap_or(0), r.iter().map(|r| r.1).max().unwrap_or(0));
                println!("dimension {d}: {} regions, rx {x0}..{x1}, rz {z0}..{z1} ({})", r.len(), dir.display());
            }
            if let Some(v) = i.version_name {
                println!("client jar:   {}", world::find_client_jar(&v).map(|p| p.display().to_string()).unwrap_or("not found".into()));
            }
        }
        Cmd::Export {
            world,
            out,
            resourcepacks,
            region,
            dimension,
            threads,
            client_jar,
            no_textures,
            no_cave_cull,
            open_edges,
            water_opacity,
            format,
            no_greedy,
            no_biome_tint,
            biome_blend,
            tint_step,
            light_strength,
            no_emission,
            lod,
            lod_center,
            lod_distances,
            no_wall_seeds,
            texture_scale,
            viewer_cache,
            cache_only,
            lod_splats,
            no_pbr,
            pbr_emission,
        } => {
            let viewer_cache = viewer_cache || cache_only;
            let lod = lod || viewer_cache || lod_splats;
            if let Some(n) = threads {
                rayon::ThreadPoolBuilder::new().num_threads(n).build_global()?;
            }
            let opts = export::Options {
                world,
                out,
                resourcepacks,
                client_jar,
                no_textures,
                region: region.as_deref().map(parse_clip).transpose()?,
                dimension,
                cave_cull: !no_cave_cull,
                seed_walls: !no_wall_seeds,
                closed_edges: !open_edges,
                water_opacity: water_opacity.clamp(0.0, 1.0),
                greedy: !no_greedy,
                biome_tint: !no_biome_tint,
                biome_blend: biome_blend.clamp(0, 7),
                tint_step: tint_step.max(1),
                light_strength: light_strength.max(0.0),
                emission: !no_emission,
                lod,
                lod_center: lod_center
                    .as_deref()
                    .map(|s| -> Result<(i32, i32)> {
                        let v: Vec<i32> = s.split(',').map(|p| p.trim().parse()).collect::<Result<_, _>>()?;
                        if v.len() != 2 {
                            bail!("--lod-center needs x,z");
                        }
                        Ok((v[0], v[1]))
                    })
                    .transpose()?,
                lod_distances: {
                    let v: Vec<f32> = lod_distances.split(',').map(|p| p.trim().parse()).collect::<Result<_, _>>()?;
                    if v.len() != 3 {
                        bail!("--lod-distances needs three values");
                    }
                    [v[0], v[1], v[2]]
                },
                format: if format == "usda" { usd::LayerFormat::Usda } else { usd::LayerFormat::Usdc },
                texture_scale,
                command_line: std::env::args().collect::<Vec<_>>().join(" "),
                viewer_cache,
                cache_only,
                lod_splats,
                pbr: !no_pbr,
                pbr_emission: pbr_emission.max(0.0),
            };
            export::run(&opts)?;
        }
    }
    Ok(())
}
