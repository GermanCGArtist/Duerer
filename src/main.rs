//! Dürer CLI – thin wrapper over the `duerer` library crate.

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use duerer::{export, litematic, mesh, usd, world};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "duerer", version, about = "Export Minecraft Java worlds (1.18+) and .litematic schematics to OpenUSD")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct ExportArgs {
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
    /// LOD item. Implies --lod.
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
    /// Incremental export: skip re-meshing and rewriting unchanged chunks/tiles
    #[arg(long)]
    incremental: bool,
    /// Do not write MaterialX layers (materials_mtlx.usda / world_mtlx.usda)
    #[arg(long)]
    no_materialx: bool,
    /// Author UsdLuxSphereLight prims for small light-emitting blocks in lights.usda
    #[arg(long)]
    usd_lights: bool,
    /// Print machine-readable JSON output on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Export a world folder (or auto-detected .litematic schematic) to a USD stage.
    Export {
        /// World folder (contains level.dat) or .litematic schematic file
        world: PathBuf,
        #[command(flatten)]
        args: ExportArgs,
    },
    /// Export a Litematica .litematic schematic directly to a USD stage.
    ExportLitematic {
        /// Path to the .litematic schematic file
        schematic: PathBuf,
        #[command(flatten)]
        args: ExportArgs,
    },
    /// Print world (or schematic) version, dimensions and region extents.
    Info {
        /// World folder or .litematic file
        world: PathBuf,
        /// Print machine-readable JSON output on stdout
        #[arg(long)]
        json: bool,
    },
}

fn parse_clip(s: &str) -> Result<mesh::Clip> {
    let v: Vec<i32> = s.split(',').map(|p| p.trim().parse::<i32>()).collect::<Result<_, _>>()?;
    if v.len() != 4 {
        bail!("--region needs x1,z1,x2,z2");
    }
    Ok(mesh::Clip { x1: v[0].min(v[2]), z1: v[1].min(v[3]), x2: v[0].max(v[2]), z2: v[1].max(v[3]) })
}

fn build_options(world: PathBuf, args: ExportArgs) -> Result<export::Options> {
    let viewer_cache = args.viewer_cache || args.cache_only;
    let lod = args.lod || viewer_cache || args.lod_splats;
    if let Some(n) = args.threads {
        rayon::ThreadPoolBuilder::new().num_threads(n).build_global()?;
    }
    Ok(export::Options {
        world,
        out: args.out,
        resourcepacks: args.resourcepacks,
        client_jar: args.client_jar,
        no_textures: args.no_textures,
        region: args.region.as_deref().map(parse_clip).transpose()?,
        dimension: args.dimension,
        cave_cull: !args.no_cave_cull,
        seed_walls: !args.no_wall_seeds,
        closed_edges: !args.open_edges,
        water_opacity: args.water_opacity.clamp(0.0, 1.0),
        greedy: !args.no_greedy,
        biome_tint: !args.no_biome_tint,
        biome_blend: args.biome_blend.clamp(0, 7),
        tint_step: args.tint_step.max(1),
        light_strength: args.light_strength.max(0.0),
        emission: !args.no_emission,
        lod,
        lod_center: args
            .lod_center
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
            let v: Vec<f32> = args.lod_distances.split(',').map(|p| p.trim().parse()).collect::<Result<_, _>>()?;
            if v.len() != 3 {
                bail!("--lod-distances needs three values");
            }
            [v[0], v[1], v[2]]
        },
        format: if args.format == "usda" { usd::LayerFormat::Usda } else { usd::LayerFormat::Usdc },
        texture_scale: args.texture_scale,
        command_line: std::env::args().collect::<Vec<_>>().join(" "),
        viewer_cache,
        cache_only: args.cache_only,
        lod_splats: args.lod_splats,
        pbr: !args.no_pbr,
        pbr_emission: args.pbr_emission.max(0.0),
        incremental: args.incremental,
        materialx: !args.no_materialx,
        usd_lights: args.usd_lights,
        quiet: args.json,
    })
}

fn run_info(world: PathBuf, json: bool) -> Result<()> {
    if litematic::is_litematic_path(&world) {
        let lit = litematic::Litematic::load(&world)?;
        let bounds = lit.bounds();
        let jar = world::find_client_jar("").map(|p| p.display().to_string());
        if json {
            let regions: Vec<serde_json::Value> = lit
                .regions
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "name": r.name,
                        "min_corner": r.min_corner,
                        "size": r.abs_size,
                        "palette_len": r.palette.len(),
                        "tile_entities": r.tile_entities.len(),
                    })
                })
                .collect();
            let obj = serde_json::json!({
                "source_kind": "litematic",
                "name": lit.metadata.name,
                "author": lit.metadata.author,
                "description": lit.metadata.description,
                "data_version": lit.metadata.minecraft_data_version,
                "litematic_version": lit.metadata.version,
                "enclosing_size": lit.metadata.enclosing_size,
                "bounds": bounds.map(|(lo, hi)| serde_json::json!({"min": lo, "max": hi})),
                "regions": regions,
                "client_jar": jar,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
        } else {
            println!("schematic:    {}", lit.metadata.name);
            println!("author:       {}", lit.metadata.author);
            println!("data version: {}", lit.metadata.minecraft_data_version);
            println!("regions:      {}", lit.regions.len());
            if let Some((lo, hi)) = bounds {
                println!("bounds:       {lo:?} .. {hi:?}");
            }
            println!("client jar:   {}", jar.unwrap_or_else(|| "not found".into()));
        }
        return Ok(());
    }

    let i = world::read_world_info(&world)?;
    let dims = world::list_dimensions(&world);
    let mut dim_infos = Vec::new();
    for d in &dims {
        let dir = world::region_dir(&world, d)?;
        let r = world::list_regions(&dir)?;
        let (x0, x1) = (r.iter().map(|r| r.0).min().unwrap_or(0), r.iter().map(|r| r.0).max().unwrap_or(0));
        let (z0, z1) = (r.iter().map(|r| r.1).min().unwrap_or(0), r.iter().map(|r| r.1).max().unwrap_or(0));
        dim_infos.push((d.clone(), r.len(), x0, x1, z0, z1, dir));
    }
    let jar = i.version_name.as_deref().and_then(world::find_client_jar).or_else(|| world::find_client_jar("")).map(|p| p.display().to_string());
    if json {
        let dims_json: Vec<serde_json::Value> = dim_infos
            .iter()
            .map(|(d, count, x0, x1, z0, z1, dir)| {
                serde_json::json!({
                    "dimension": d,
                    "regions": count,
                    "rx_min": x0,
                    "rx_max": x1,
                    "rz_min": z0,
                    "rz_max": z1,
                    "path": dir.display().to_string(),
                })
            })
            .collect();
        let obj = serde_json::json!({
            "source_kind": "world",
            "level_name": i.level_name,
            "version": i.version_name,
            "data_version": i.data_version,
            "dimensions": dims_json,
            "client_jar": jar,
        });
        println!("{}", serde_json::to_string_pretty(&obj)?);
    } else {
        println!("level name:   {}", i.level_name.unwrap_or_default());
        println!("version:      {}", i.version_name.clone().unwrap_or_default());
        println!("data version: {}", i.data_version.unwrap_or(0));
        for (d, count, x0, x1, z0, z1, dir) in dim_infos {
            println!("dimension {d}: {count} regions, rx {x0}..{x1}, rz {z0}..{z1} ({})", dir.display());
        }
        println!("client jar:   {}", jar.unwrap_or_else(|| "not found".into()));
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Info { world, json } => run_info(world, json)?,
        Cmd::Export { world, args } => {
            let print_json = args.json;
            let opts = build_options(world, args)?;
            let stats = export::run(&opts)?;
            if print_json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
            }
        }
        Cmd::ExportLitematic { schematic, args } => {
            if !schematic.is_file() {
                bail!("schematic file not found: {}", schematic.display());
            }
            let print_json = args.json;
            let opts = build_options(schematic, args)?;
            let stats = export::run(&opts)?;
            if print_json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
            }
        }
    }
    Ok(())
}
