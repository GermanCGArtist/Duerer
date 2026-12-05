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
//! Dürer – Minecraft Java (1.18+) → OpenUSD exporter library.

pub mod anvil;
pub mod assets;
pub mod bentity;
pub mod biome;
pub mod entity;
pub mod export;
pub mod font;
pub mod greedy;
pub mod incremental;
pub mod light;
pub mod litematic;
pub mod lod;
pub mod mesh;
pub mod model;
pub mod nbt;
pub mod registry;
pub mod splat;
pub mod textures;
pub mod usd;
pub mod vcache;
pub mod world;
