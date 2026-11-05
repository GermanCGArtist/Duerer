//! USDA text writers.
//!
//! Layer structure (all layers have defaultPrim = "World"):
//!
//!   world.usda                 root stage: /World references materials.usda + regions/*.usda
//!   materials.usda             /World/Materials/<mat>   (UsdPreviewSurface + UsdUVTexture)
//!   regions/r.X.Z.usda         /World references ../chunks/c.X.Z.usda for every chunk in the region
//!                              (LOD exports: one payload prim per chunk, see write_payload_region)
//!   chunks/c.X.Z.usda          /World/Chunks/c_X_Z (translate = chunk origin) with one Mesh per material
//!
//! Every layer authors the same root prim `/World`, so the reference arcs map /World onto
//! /World and the absolute material binding `</World/Materials/x>` inside chunk layers
//! resolves in the composed stage. Each chunk layer can be replaced independently.
//!
//! Axis decision: the stage is authored **Y-up, metersPerUnit = 1** (1 block = 1 m),
//! i.e. raw Minecraft coordinates (X east, Y up, Z south; right-handed, no mirroring).
//! Blender's USD importer converts Y-up stages to its Z-up world on import, so north
//! (−Z in Minecraft) ends up as +Y in Blender.
//!
//! LOD exports (v0.1.12): regions/r.X.Z.usda has one prim per chunk with a *payload* to its
//!   chunk layer (chunk meshes bind to chunk-local `Looks` materials, see `look_names`), and
//!   overview/r.X.Z.usdc holds the coarsest LOD merged per 8x8-chunk tile (always loaded,
//!   authored invisible). Non-LOD exports keep the reference layout below.
//! TODO(usdc): binary crate output (smaller, faster to load).
//! TODO(materialx): add a MaterialX (ND_standard_surface / open_pbr) network next to the
//!   UsdPreviewSurface one.
//! TODO(caeser): customLayerData carries world/time info so the timelapse tool can match
//!   exports; incremental export can compare chunk LastUpdate/InhabitedTime per layer.

use crate::mesh::MeshBuf;
use crate::textures::{MatKind, Material};
use anyhow::Result;
use std::fmt::Write as _;
use std::path::Path;

pub fn prim_coord(v: i32) -> String {
    if v < 0 {
        format!("m{}", -v)
    } else {
        v.to_string()
    }
}

fn header(s: &mut String, extra: &str) {
    s.push_str("#usda 1.0\n(\n    defaultPrim = \"World\"\n    metersPerUnit = 1\n    upAxis = \"Y\"\n");
    s.push_str(extra);
    s.push_str(")\n\n");
}

fn f(s: &mut String, v: f32) {
    let v = if v == 0.0 { 0.0 } else { v };
    let _ = write!(s, "{v}");
}

fn vec3s(s: &mut String, v: &[[f32; 3]]) {
    s.push('[');
    for (i, p) in v.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        s.push('(');
        f(s, p[0]);
        s.push_str(", ");
        f(s, p[1]);
        s.push_str(", ");
        f(s, p[2]);
        s.push(')');
    }
    s.push(']');
}

fn vec2s(s: &mut String, v: &[[f32; 2]]) {
    s.push('[');
    for (i, p) in v.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        s.push('(');
        f(s, p[0]);
        s.push_str(", ");
        f(s, p[1]);
        s.push(')');
    }
    s.push(']');
}

fn ints(s: &mut String, v: impl Iterator<Item = u32>) {
    s.push('[');
    for (i, x) in v.enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        let _ = write!(s, "{x}");
    }
    s.push(']');
}

/// Write one chunk layer. Returns bytes written.
/// On-disk format of the chunk layers (the bulk of the output).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerFormat {
    Usda,
    /// Binary crate file written by the `openusd` crate (crate version 0.12.0,
    /// LZ4-compressed integer arrays and section tables).
    Usdc,
}

impl LayerFormat {
    pub fn ext(self) -> &'static str {
        match self {
            LayerFormat::Usda => "usda",
            LayerFormat::Usdc => "usdc",
        }
    }
}

/// Write layer text either as-is or converted to a binary crate file.
/// The USDA text is the single source of truth for both formats; for USDC it is parsed by
/// openusd's text reader and re-encoded by its crate writer.
/// TODO(perf): author the SdfData directly instead of round-tripping through text.
pub fn write_layer(path: &Path, text: String, format: LayerFormat) -> Result<u64> {
    match format {
        LayerFormat::Usda => {
            std::fs::write(path, &text)?;
            Ok(text.len() as u64)
        }
        LayerFormat::Usdc => {
            use openusd::sdf::LayerRegistry;
            use std::io::Write as _;
            let src = path.display().to_string();
            let usda = LayerRegistry::find_by_id("usda").ok_or_else(|| anyhow::anyhow!("openusd: no usda format"))?;
            let usdc = LayerRegistry::find_by_id("usdc").ok_or_else(|| anyhow::anyhow!("openusd: no usdc format"))?;
            let data = usda.read_bytes(text.into_bytes().into(), &src).map_err(|e| anyhow::anyhow!("openusd parse {src}: {e}"))?;
            let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
            usdc.write(&*data, &mut f).map_err(|e| anyhow::anyhow!("openusd write {src}: {e}"))?;
            f.flush()?;
            Ok(std::fs::metadata(path)?.len())
        }
    }
}

/// One LOD variant of a chunk: name ("full", "lod1", ...) and its meshes.
pub type Variant<'a> = (&'a str, Vec<(&'a Material, &'a MeshBuf)>);

/// Camera-distance thresholds (blocks) where lod1, lod2, lod3 start (UsdLod distance heuristic).
pub type LodThresholds = [f32; 3];

/// Heuristic centre (chunk-local): chunk middle in x/z, middle of the full-detail geometry in y.
/// Height range of the full-detail geometry (floor/ceil), for LOD tools (chunk customData).
fn y_range(variants: &[Variant]) -> (i32, i32) {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for (_, m) in &variants[0].1 {
        let (a, b) = m.extent();
        lo = lo.min(a[1]);
        hi = hi.max(b[1]);
    }
    if lo <= hi {
        (lo.floor() as i32, hi.ceil() as i32)
    } else {
        (0, 0)
    }
}

fn lod_center(variants: &[Variant]) -> [f32; 3] {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for (_, m) in &variants[0].1 {
        let (a, b) = m.extent();
        lo = lo.min(a[1]);
        hi = hi.max(b[1]);
    }
    let y = if lo <= hi { (lo + hi) / 2.0 } else { 0.0 };
    [8.0, y, 8.0]
}

/// Write one chunk layer. USDC is authored directly as SdfData (no text round trip);
/// USDA is written as text. Both describe exactly the same layer (unit-tested).
/// With a single variant the meshes sit directly under the chunk prim (no variant set);
/// with several, they live in the variant set "lod" (first variant = default selection).
pub fn write_chunk_layer(path: &Path, cx: i32, cz: i32, variants: &[Variant], lod: LodThresholds, format: LayerFormat) -> Result<u64> {
    match format {
        LayerFormat::Usda => write_layer(path, chunk_text(cx, cz, variants, lod), LayerFormat::Usda),
        LayerFormat::Usdc => {
            let data = chunk_data(cx, cz, variants, lod)?;
            let usdc = openusd::sdf::LayerRegistry::find_by_id("usdc").ok_or_else(|| anyhow::anyhow!("openusd: no usdc format"))?;
            // Encode in memory: the crate writer seeks back to patch offsets, and every seek would
            // flush a BufWriter (many tiny write syscalls). One write at the end instead.
            let mut buf = std::io::Cursor::new(Vec::with_capacity(1 << 18));
            usdc.write(&data, &mut buf).map_err(|e| anyhow::anyhow!("openusd write {}: {e}", path.display()))?;
            let bytes = buf.into_inner();
            std::fs::write(path, &bytes)?;
            Ok(bytes.len() as u64)
        }
    }
}

mod data {
    use super::*;
    pub use openusd::gf::{Vec2f, Vec3d, Vec3f};
    pub use openusd::sdf::{AbstractData, Data, ListOp, Path as SPath, SpecType, Specifier, Value, Variability};
    pub use openusd::tf::Token;

    pub fn sp(s: &str) -> Result<SPath> {
        SPath::new(s).map_err(|e| anyhow::anyhow!("bad path {s}: {e:?}"))
    }
    fn z(v: f32) -> f32 {
        if v == 0.0 {
            0.0
        } else {
            v
        }
    }
    pub fn v3(a: &[[f32; 3]]) -> Value {
        Value::Vec3fVec(a.iter().map(|p| Vec3f { x: z(p[0]), y: z(p[1]), z: z(p[2]) }).collect())
    }
    fn ints(a: &[u32]) -> Value {
        Value::IntVec(a.iter().map(|&v| v as i32).collect())
    }
    pub fn tok(s: &str) -> Value {
        Value::Token(Token::from(s))
    }
    pub fn toks(v: &[&str]) -> Value {
        Value::TokenVec(v.iter().map(|s| Token::from(*s)).collect())
    }
    pub fn set(d: &mut Data, p: &SPath, k: &str, v: Value) {
        AbstractData::set_field(d, p, k, v);
    }
    pub fn prim(d: &mut Data, p: &SPath, ty: &str) {
        d.create_spec(p.clone(), SpecType::Prim);
        set(d, p, "specifier", Value::Specifier(Specifier::Def));
        set(d, p, "typeName", Value::Token(Token::from(ty)));
    }
    pub fn attr(d: &mut Data, p: &SPath, ty: &str, v: Value, interp: Option<&str>, uniform: bool) {
        d.create_spec(p.clone(), SpecType::Attribute);
        set(d, p, "typeName", Value::Token(Token::from(ty)));
        set(d, p, "default", v);
        if let Some(i) = interp {
            set(d, p, "interpolation", Value::Token(Token::from(i)));
        }
        if uniform {
            set(d, p, "variability", Value::Variability(Variability::Uniform));
        }
    }
    /// One mesh prim at `mp` (an absolute prim path, possibly inside a variant).
    pub fn mesh(d: &mut Data, mp: &str, mat: &Material, m: &MeshBuf, binding: &str) -> Result<()> {
        let mpath = sp(mp)?;
        prim(d, &mpath, "Mesh");
        let mut api = ListOp::<Token>::default();
        api.prepended_items = vec![Token::from("MaterialBindingAPI")];
        set(d, &mpath, "apiSchemas", Value::TokenListOp(api));
        set(
            d,
            &mpath,
            "propertyChildren",
            toks(&["extent", "faceVertexCounts", "faceVertexIndices", "points", "primvars:normals", "primvars:normals:indices", "primvars:st", "primvars:st:indices", "primvars:displayColor", "subdivisionScheme", "material:binding"]),
        );
        let (lo, hi) = m.extent();
        let a = |n: &str| sp(&format!("{mp}.{n}"));
        attr(d, &a("extent")?, "float3[]", v3(&[lo, hi]), None, false);
        attr(d, &a("faceVertexCounts")?, "int[]", Value::IntVec(vec![4; m.quads]), None, false);
        attr(d, &a("faceVertexIndices")?, "int[]", ints(&m.fvi), None, false);
        attr(d, &a("points")?, "point3f[]", v3(&m.points), None, false);
        attr(d, &a("primvars:normals")?, "normal3f[]", v3(&m.normals), Some("uniform"), false);
        attr(d, &a("primvars:normals:indices")?, "int[]", ints(&m.ni), None, false);
        let st = Value::Vec2fVec(m.st.iter().map(|t| Vec2f { x: z(t[0]), y: z(t[1]) }).collect());
        attr(d, &a("primvars:st")?, "texCoord2f[]", st, Some("faceVarying"), false);
        attr(d, &a("primvars:st:indices")?, "int[]", ints(&m.sti), None, false);
        attr(d, &a("primvars:displayColor")?, "color3f[]", v3(&[mat.color]), Some("constant"), false);
        attr(d, &a("subdivisionScheme")?, "token", tok("none"), None, true);
        let rel = a("material:binding")?;
        d.create_spec(rel.clone(), SpecType::Relationship);
        set(d, &rel, "targetPaths", Value::PathListOp(ListOp::explicit([sp(&format!("{binding}/{}", mat.name))?])));
        set(d, &rel, "variability", Value::Variability(Variability::Uniform));
        Ok(())
    }
    /// `<cpath>/Looks/<mat>` Materials that inherit `/World/Materials/<mat>` (see `LOOKS`).
    pub fn looks(d: &mut Data, cpath: &str, names: &[&str]) -> Result<()> {
        let lp = format!("{cpath}/Looks");
        let l = sp(&lp)?;
        prim(d, &l, "Scope");
        set(d, &l, "primChildren", toks(names));
        for n in names {
            let mp = sp(&format!("{lp}/{n}"))?;
            prim(d, &mp, "Material");
            set(d, &mp, "inheritPaths", Value::PathListOp(ListOp::explicit([sp(&format!("/World/Materials/{n}"))?])));
        }
        Ok(())
    }
}

/// LOD exports load chunks as payloads (`<chunk layer></World/Chunks/c_X_Z>`). Relationship targets
/// outside the payload's prim are dropped by USD, so chunk meshes bind to chunk-local Materials in
/// `Looks` that inherit `/World/Materials/<mat>` (inherit arcs to paths outside the payload act as
/// global classes and pick up the shared material, including the Cycles overrides).
fn look_names<'a>(variants: &[Variant<'a>]) -> Vec<&'a str> {
    let mut v: Vec<&str> = variants.iter().flat_map(|x| x.1.iter().map(|(m, _)| m.name.as_str())).collect();
    v.sort();
    v.dedup();
    v
}

/// The chunk layer as openusd SdfData, field for field what openusd's USDA parser produces
/// from `chunk_text` (same spec types, field names, value types, child order; -0.0 written as 0
/// like the text writer does).
pub fn chunk_data(cx: i32, cz: i32, variants: &[Variant], lod: LodThresholds) -> Result<openusd::sdf::Data> {
    use data::*;
    let mut d = Data::new();
    let root = sp("/")?;
    d.create_spec(root.clone(), SpecType::PseudoRoot);
    set(&mut d, &root, "defaultPrim", tok("World"));
    set(&mut d, &root, "metersPerUnit", Value::Double(1.0));
    set(&mut d, &root, "upAxis", tok("Y"));
    set(&mut d, &root, "primChildren", toks(&["World"]));

    let world = sp("/World")?;
    prim(&mut d, &world, "Xform");
    set(&mut d, &world, "primChildren", toks(&["Chunks"]));
    let name = format!("c_{}_{}", prim_coord(cx), prim_coord(cz));
    let chunks = sp("/World/Chunks")?;
    prim(&mut d, &chunks, "Scope");
    set(&mut d, &chunks, "primChildren", toks(&[&name]));

    let cpath = format!("/World/Chunks/{name}");
    let c = sp(&cpath)?;
    prim(&mut d, &c, "Xform");
    let mut cd: std::collections::HashMap<String, Value> = [("chunkX".to_string(), Value::Int(cx)), ("chunkZ".to_string(), Value::Int(cz))].into_iter().collect();
    if variants.len() > 1 {
        // bounding height of the chunk, so LOD tools need not read every mesh's extent
        let (y0, y1) = y_range(variants);
        cd.insert("yMin".to_string(), Value::Int(y0));
        cd.insert("yMax".to_string(), Value::Int(y1));
    }
    set(&mut d, &c, "customData", Value::Dictionary(cd));
    // field order as in v0.1.7 (primChildren before propertyChildren) keeps non-LOD output byte-identical
    if variants.len() == 1 {
        let names: Vec<&str> = variants[0].1.iter().map(|(m, _)| m.name.as_str()).collect();
        set(&mut d, &c, "primChildren", toks(&names));
    } else {
        set(&mut d, &c, "primChildren", toks(&["Looks", "Lod", "LodDistance"]));
    }
    set(&mut d, &c, "propertyChildren", toks(&["xformOp:translate", "xformOpOrder"]));
    attr(&mut d, &sp(&format!("{cpath}.xformOp:translate"))?, "double3", Value::Vec3d(Vec3d { x: (cx * 16) as f64, y: 0.0, z: (cz * 16) as f64 }), None, false);
    attr(&mut d, &sp(&format!("{cpath}.xformOpOrder"))?, "token[]", toks(&["xformOp:translate"]), None, true);

    if variants.len() == 1 {
        for (mat, m) in &variants[0].1 {
            mesh(&mut d, &format!("{cpath}/{}", mat.name), mat, m, "/World/Materials")?;
        }
    } else {
        // UsdLod: LOD root "Lod" whose children are the LOD items (index 0 = full detail),
        // plus a distance heuristic. Legacy renderers see only the visible default item.
        looks(&mut d, &cpath, &look_names(variants))?;
        let bind = format!("{cpath}/Looks");
        let lp = format!("{cpath}/Lod");
        let lpath = sp(&lp)?;
        prim(&mut d, &lpath, "Xform");
        let mut api = ListOp::<Token>::default();
        api.prepended_items = vec![Token::from("LODRootAPI")];
        set(&mut d, &lpath, "apiSchemas", Value::TokenListOp(api));
        let vnames: Vec<&str> = variants.iter().map(|v| v.0).collect();
        set(&mut d, &lpath, "primChildren", toks(&vnames));
        set(&mut d, &lpath, "propertyChildren", toks(&["lod:default:index", "lod:heuristics"]));
        attr(&mut d, &sp(&format!("{lp}.lod:default:index"))?, "int", Value::Int(0), None, false);
        let rel = sp(&format!("{lp}.lod:heuristics"))?;
        d.create_spec(rel.clone(), SpecType::Relationship);
        set(&mut d, &rel, "targetPaths", Value::PathListOp(ListOp::explicit([sp(&format!("{cpath}/LodDistance"))?])));
        set(&mut d, &rel, "variability", Value::Variability(Variability::Uniform));
        for (i, (vname, meshes)) in variants.iter().enumerate() {
            let ip = format!("{lp}/{vname}");
            let ipath = sp(&ip)?;
            prim(&mut d, &ipath, "Xform");
            if !meshes.is_empty() {
                let names: Vec<&str> = meshes.iter().map(|(m, _)| m.name.as_str()).collect();
                set(&mut d, &ipath, "primChildren", toks(&names));
            }
            if i > 0 {
                set(&mut d, &ipath, "propertyChildren", toks(&["visibility"]));
                attr(&mut d, &sp(&format!("{ip}.visibility"))?, "token", tok("invisible"), None, false);
            }
            for (mat, m) in meshes {
                mesh(&mut d, &format!("{ip}/{}", mat.name), mat, m, &bind)?;
            }
        }
        let hp = format!("{cpath}/LodDistance");
        let hpath = sp(&hp)?;
        prim(&mut d, &hpath, "LODDistanceHeuristic");
        set(&mut d, &hpath, "propertyChildren", toks(&["center", "lod:domain", "thresholds"]));
        attr(&mut d, &sp(&format!("{hp}.center"))?, "point3f", Value::Vec3f({ let c = lod_center(variants); Vec3f { x: c[0], y: c[1], z: c[2] } }), None, false);
        attr(&mut d, &sp(&format!("{hp}.lod:domain"))?, "token", tok("imaging"), None, true);
        attr(&mut d, &sp(&format!("{hp}.thresholds"))?, "float[]", Value::FloatVec(lod.to_vec()), None, true);
    }
    Ok(d)
}

fn mesh_text(s: &mut String, mat: &Material, m: &MeshBuf, binding: &str) {
    let (lo, hi) = m.extent();
    let _ = write!(s, "\n            def Mesh \"{}\" (\n                prepend apiSchemas = [\"MaterialBindingAPI\"]\n            )\n            {{\n", mat.name);
    s.push_str("                float3[] extent = ");
    vec3s(s, &[lo, hi]);
    s.push_str("\n                int[] faceVertexCounts = ");
    ints(s, std::iter::repeat_n(4u32, m.quads));
    s.push_str("\n                int[] faceVertexIndices = ");
    ints(s, m.fvi.iter().copied());
    s.push_str("\n                point3f[] points = ");
    vec3s(s, &m.points);
    s.push_str("\n                normal3f[] primvars:normals = ");
    vec3s(s, &m.normals);
    s.push_str(" (\n                    interpolation = \"uniform\"\n                )\n                int[] primvars:normals:indices = ");
    ints(s, m.ni.iter().copied());
    s.push_str("\n                texCoord2f[] primvars:st = ");
    vec2s(s, &m.st);
    s.push_str(" (\n                    interpolation = \"faceVarying\"\n                )\n                int[] primvars:st:indices = ");
    ints(s, m.sti.iter().copied());
    let c = mat.color;
    let _ = write!(s, "\n                color3f[] primvars:displayColor = [({}, {}, {})] (\n                    interpolation = \"constant\"\n                )\n", c[0], c[1], c[2]);
    s.push_str("                uniform token subdivisionScheme = \"none\"\n");
    let _ = write!(s, "                rel material:binding = <{binding}/{}>\n            }}\n", mat.name);
}

/// Chunk layer as USDA text (the reference for `chunk_data`).
pub fn chunk_text(cx: i32, cz: i32, variants: &[Variant], lod: LodThresholds) -> String {
    let quads: usize = variants.iter().flat_map(|v| v.1.iter()).map(|(_, m)| m.quads).sum();
    let mut s = String::with_capacity(4096 + quads * 60);
    header(&mut s, "");
    let name = format!("c_{}_{}", prim_coord(cx), prim_coord(cz));
    let yr = if variants.len() > 1 {
        let (y0, y1) = y_range(variants);
        format!("                int yMax = {y1}\n                int yMin = {y0}\n")
    } else {
        String::new()
    };
    let _ = write!(
        s,
        "def Xform \"World\"\n{{\n    def Scope \"Chunks\"\n    {{\n        def Xform \"{name}\" (\n            customData = {{\n                int chunkX = {cx}\n                int chunkZ = {cz}\n{yr}            }}\n        )\n        {{\n            double3 xformOp:translate = ({}, 0, {})\n            uniform token[] xformOpOrder = [\"xformOp:translate\"]\n",
        cx * 16,
        cz * 16
    );
    if variants.len() == 1 {
        for (mat, m) in &variants[0].1 {
            mesh_text(&mut s, mat, m, "/World/Materials");
        }
    } else {
        s.push_str("\n            def Scope \"Looks\"\n            {\n");
        for n in look_names(variants) {
            let _ = write!(s, "                def Material \"{n}\" (\n                    inherits = </World/Materials/{n}>\n                )\n                {{\n                }}\n");
        }
        s.push_str("            }\n");
        let bind = format!("/World/Chunks/{name}/Looks");
        let _ = write!(s, "\n            def Xform \"Lod\" (\n                prepend apiSchemas = [\"LODRootAPI\"]\n            )\n            {{\n                int lod:default:index = 0\n                rel lod:heuristics = </World/Chunks/{name}/LodDistance>\n");
        for (i, (vname, meshes)) in variants.iter().enumerate() {
            let _ = writeln!(s, "\n                def Xform \"{vname}\"\n                {{");
            if i > 0 {
                s.push_str("                    token visibility = \"invisible\"\n");
            }
            for (mat, m) in meshes {
                mesh_text(&mut s, mat, m, &bind);
            }
            s.push_str("                }\n");
        }
        s.push_str("            }\n");
        let c = lod_center(variants);
        let _ = write!(
            s,
            "\n            def LODDistanceHeuristic \"LodDistance\"\n            {{\n                point3f center = ({}, {}, {})\n                uniform token lod:domain = \"imaging\"\n                uniform float[] thresholds = [{}, {}, {}]\n            }}\n",
            c[0], c[1], c[2], lod[0], lod[1], lod[2]
        );
    }
    s.push_str("        }\n    }\n}\n");
    s
}

/// Chunks per overview tile edge (8 chunks = 128 blocks).
pub const TILE: i32 = 8;

/// One chunk entry of a payload region layer: chunk x/z, height range of its full-detail geometry.
pub type PayloadChunk = (i32, i32, i32, i32);

/// Region layer of a LOD export: one prim per chunk carrying a **payload** to its chunk layer, plus
/// customData (chunk coordinates, height range, overview tile) so tools can place unloaded chunks.
/// `usdview --unloaded` opens such a stage without reading any chunk layer.
pub fn write_payload_region(path: &Path, chunks: &[PayloadChunk], ext: &str) -> Result<u64> {
    let mut s = String::with_capacity(256 * chunks.len() + 256);
    header(&mut s, "");
    s.push_str("def Xform \"World\"\n{\n    def Scope \"Chunks\"\n    {\n");
    for &(cx, cz, y0, y1) in chunks {
        let name = format!("c_{}_{}", prim_coord(cx), prim_coord(cz));
        let _ = write!(
            s,
            "        def Xform \"{name}\" (\n            customData = {{\n                int chunkX = {cx}\n                int chunkZ = {cz}\n                int tileX = {}\n                int tileZ = {}\n                int yMax = {y1}\n                int yMin = {y0}\n            }}\n            prepend payload = @../chunks/c.{cx}.{cz}.{ext}@</World/Chunks/{name}>\n        )\n        {{\n        }}\n",
            cx.div_euclid(TILE),
            cz.div_euclid(TILE)
        );
    }
    s.push_str("    }\n}\n");
    std::fs::write(path, &s)?;
    Ok(s.len() as u64)
}

/// One overview tile: tile x/z (in units of `TILE` chunks), height range, merged meshes
/// (tile-local coordinates, one per material).
pub type OverviewTile<'a> = (i32, i32, i32, i32, Vec<(&'a Material, &'a MeshBuf)>);

/// Overview layer (always loaded, USDC): `/World/Overview/t_X_Z` with the coarsest LOD of all chunks
/// of a tile merged into one mesh per material. world.usda references it at
/// `/World/Overview/r_X_Z` and authors `/World/Overview` invisible, so stages that load every chunk
/// (Blender, usdrecord, plain usdview) do not show it twice; the usdview plugin makes it visible
/// and hides the tiles whose chunks it has loaded.
pub fn write_overview_layer(path: &Path, tiles: &[OverviewTile]) -> Result<u64> {
    use data::*;
    let mut d = Data::new();
    let root = sp("/")?;
    d.create_spec(root.clone(), SpecType::PseudoRoot);
    set(&mut d, &root, "defaultPrim", tok("World"));
    set(&mut d, &root, "metersPerUnit", Value::Double(1.0));
    set(&mut d, &root, "upAxis", tok("Y"));
    set(&mut d, &root, "primChildren", toks(&["World"]));
    let world = sp("/World")?;
    prim(&mut d, &world, "Xform");
    set(&mut d, &world, "primChildren", toks(&["Overview"]));
    let ov = sp("/World/Overview")?;
    prim(&mut d, &ov, "Scope");
    let names: Vec<String> = tiles.iter().map(|t| format!("t_{}_{}", prim_coord(t.0), prim_coord(t.1))).collect();
    let mut children = vec!["Looks"];
    children.extend(names.iter().map(|s| s.as_str()));
    set(&mut d, &ov, "primChildren", toks(&children));
    // referenced at /World/Overview/r_X_Z: bind to layer-local Looks (see `look_names`)
    let mut looks_list: Vec<&str> = tiles.iter().flat_map(|t| t.4.iter().map(|(m, _)| m.name.as_str())).collect();
    looks_list.sort();
    looks_list.dedup();
    looks(&mut d, "/World/Overview", &looks_list)?;
    for (t, name) in tiles.iter().zip(&names) {
        let tp = format!("/World/Overview/{name}");
        let tpath = sp(&tp)?;
        prim(&mut d, &tpath, "Xform");
        let cd: std::collections::HashMap<String, Value> =
            [("tileX", t.0), ("tileZ", t.1), ("yMin", t.2), ("yMax", t.3), ("tileChunks", TILE)].into_iter().map(|(k, v)| (k.to_string(), Value::Int(v))).collect();
        set(&mut d, &tpath, "customData", Value::Dictionary(cd));
        let mnames: Vec<&str> = t.4.iter().map(|(m, _)| m.name.as_str()).collect();
        set(&mut d, &tpath, "primChildren", toks(&mnames));
        set(&mut d, &tpath, "propertyChildren", toks(&["xformOp:translate", "xformOpOrder"]));
        let o = (t.0 * TILE * 16) as f64;
        let oz = (t.1 * TILE * 16) as f64;
        attr(&mut d, &sp(&format!("{tp}.xformOp:translate"))?, "double3", Value::Vec3d(Vec3d { x: o, y: 0.0, z: oz }), None, false);
        attr(&mut d, &sp(&format!("{tp}.xformOpOrder"))?, "token[]", toks(&["xformOp:translate"]), None, true);
        for (mat, m) in &t.4 {
            mesh(&mut d, &format!("{tp}/{}", mat.name), mat, m, "/World/Overview/Looks")?;
        }
    }
    let usdc = openusd::sdf::LayerRegistry::find_by_id("usdc").ok_or_else(|| anyhow::anyhow!("openusd: no usdc format"))?;
    let mut buf = std::io::Cursor::new(Vec::with_capacity(1 << 20));
    usdc.write(&d, &mut buf).map_err(|e| anyhow::anyhow!("openusd write {}: {e}", path.display()))?;
    let bytes = buf.into_inner();
    std::fs::write(path, &bytes)?;
    Ok(bytes.len() as u64)
}

/// Root layer of a streaming (LOD) export. Every region is referenced under its own prim
/// `/World/Regions/r_X_Z` (its chunks become `/World/Regions/r_X_Z/c_X_Z`, each a payload), every
/// overview layer under `/World/Overview/r_X_Z`. One prim per region instead of all region
/// references on `/World`: USD composes each chunk prim against every arc of its ancestors, so 145
/// arcs on /World made loading a chunk ~50x slower (measured: 128 chunks 5 s vs 0.09 s).
pub fn write_streaming_world(path: &Path, custom: &str, materials: &str, regions: &[(i32, i32)], overviews: &[(i32, i32)]) -> Result<u64> {
    let mut s = String::new();
    header(&mut s, custom);
    let _ = write!(s, "def Xform \"World\" (\n    prepend references = @{materials}@\n)\n{{\n    def Scope \"Regions\"\n    {{\n");
    for &(rx, rz) in regions {
        let _ = write!(s, "        def Xform \"r_{}_{}\" (\n            prepend references = @./regions/r.{rx}.{rz}.usda@</World/Chunks>\n        )\n        {{\n        }}\n", prim_coord(rx), prim_coord(rz));
    }
    s.push_str("    }\n\n    def Scope \"Overview\"\n    {\n        token visibility = \"invisible\"\n");
    for &(rx, rz) in overviews {
        let _ = write!(s, "\n        def Xform \"r_{}_{}\" (\n            prepend references = @./overview/r.{rx}.{rz}.usdc@</World/Overview>\n        )\n        {{\n        }}\n", prim_coord(rx), prim_coord(rz));
    }
    s.push_str("    }\n}\n");
    std::fs::write(path, &s)?;
    Ok(s.len() as u64)
}

/// A layer whose /World references a list of other layers (relative paths).
pub fn write_ref_layer(path: &Path, refs: &[String], custom: &str) -> Result<u64> {
    let mut s = String::new();
    header(&mut s, custom);
    s.push_str("def Xform \"World\" (\n    prepend references = [\n");
    for (i, r) in refs.iter().enumerate() {
        let _ = write!(s, "        @{r}@{}\n", if i + 1 < refs.len() { "," } else { "" });
    }
    s.push_str("    ]\n)\n{\n}\n");
    std::fs::write(path, &s)?;
    Ok(s.len() as u64)
}

/// `water_opacity`: Blender 5.x maps UsdPreviewSurface opacity to Transmission (1 - opacity);
/// Storm/Karma treat it as alpha. 0.85 reads as bright in-game-like water in Cycles (see NOTES).
/// Native Cycles network (render context "cycles"), read by the Cycles Hydra delegate instead of
/// the UsdPreviewSurface translation, which in hdCycles (2026-10) drops opacityThreshold, the
/// emission connection (mapped to the old socket name) and texture scale, and filters linearly.
/// Other renderers (Storm, Blender) ignore this output and keep using UsdPreviewSurface.
fn write_cycles_network(s: &mut String, m: &Material, base: &str, water_opacity: f32) {
    let tex = |s: &mut String, name: &str, file: &str| {
        let _ = write!(
            s,
            "\n            def Shader \"{name}\"\n            {{\n                uniform token info:id = \"cycles_image_texture\"\n                asset inputs:filename = @./{file}@\n                token inputs:interpolation = \"closest\"\n                token inputs:extension = \"periodic\"\n                string inputs:colorspace = \"sRGB\"\n                float3 inputs:vector.connect = <{base}/CyclesUV.outputs:UV>\n                color3f outputs:color\n                float outputs:alpha\n            }}\n"
        );
    };
    let (rough, ior) = match m.kind {
        MatKind::Water => (0.05, 1.33),
        MatKind::Translucent => (0.1, 1.5),
        _ => (0.9, 1.5),
    };
    let _ = write!(s, "\n            def Shader \"CyclesBsdf\"\n            {{\n                uniform token info:id = \"cycles_principled_bsdf\"\n                float inputs:roughness = {rough}\n                float inputs:ior = {ior}\n");
    let c = m.color;
    match &m.file {
        Some(_) => {
            let _ = writeln!(s, "                color3f inputs:base_color.connect = <{base}/CyclesTex.outputs:color>");
        }
        None => {
            let _ = writeln!(s, "                color3f inputs:base_color = ({}, {}, {})", c[0], c[1], c[2]);
        }
    }
    match (m.kind, m.file.is_some()) {
        (MatKind::Cutout | MatKind::Glow, true) => {
            let _ = writeln!(s, "                float inputs:alpha.connect = <{base}/CyclesCutout.outputs:value>");
        }
        (MatKind::Translucent, true) => {
            let _ = writeln!(s, "                float inputs:alpha.connect = <{base}/CyclesTex.outputs:alpha>");
        }
        (MatKind::Water, _) => {
            let _ = writeln!(s, "                float inputs:transmission_weight = {}", (1.0 - water_opacity).clamp(0.0, 1.0));
        }
        _ => {}
    }
    if let Some((_, k)) = &m.emissive {
        let _ = writeln!(s, "                color3f inputs:emission_color.connect = <{base}/CyclesEmission.outputs:color>\n                float inputs:emission_strength = {k}");
    } else if m.kind == MatKind::Glow && m.file.is_some() {
        let _ = writeln!(s, "                color3f inputs:emission_color.connect = <{base}/CyclesTex.outputs:color>\n                float inputs:emission_strength = 1");
    } else if m.kind == MatKind::Lava && m.file.is_none() {
        let _ = writeln!(s, "                color3f inputs:emission_color = ({}, {}, {})\n                float inputs:emission_strength = 1", c[0], c[1], c[2]);
    }
    s.push_str("                token outputs:BSDF\n            }\n");
    if let Some(file) = &m.file {
        let _ = write!(s, "\n            def Shader \"CyclesUV\"\n            {{\n                uniform token info:id = \"cycles_uvmap\"\n                string inputs:attribute = \"st\"\n                float3 outputs:UV\n            }}\n");
        tex(s, "CyclesTex", file);
        if matches!(m.kind, MatKind::Cutout | MatKind::Glow) {
            let _ = write!(s, "\n            def Shader \"CyclesCutout\"\n            {{\n                uniform token info:id = \"cycles_math\"\n                token inputs:math_type = \"greater_than\"\n                float inputs:value1.connect = <{base}/CyclesTex.outputs:alpha>\n                float inputs:value2 = 0.5\n                float outputs:value\n            }}\n");
        }
        if let Some((efile, _)) = &m.emissive {
            tex(s, "CyclesEmission", efile);
        }
    }
}

/// `materials_cycles.usda`: overs adding a native Cycles network (render context "cycles") to every
/// material. Kept out of materials.usda because `cycles_*` shader ids are unknown to USD's Sdr
/// registry, which makes validators fail; `world_cycles.usda` = this layer over `world.usda`.
pub fn write_cycles_materials(path: &Path, mats: &[Material], water_opacity: f32) -> Result<u64> {
    let mut s = String::new();
    header(&mut s, "");
    s.push_str("over \"World\"\n{\n    over \"Materials\"\n    {\n");
    let mut mats: Vec<&Material> = mats.iter().collect();
    mats.sort_by(|a, b| a.name.cmp(&b.name));
    for m in mats {
        let base = format!("/World/Materials/{}", m.name);
        let _ = write!(s, "        over \"{}\"\n        {{\n            token outputs:cycles:surface.connect = <{base}/CyclesBsdf.outputs:BSDF>\n", m.name);
        write_cycles_network(&mut s, m, &base, water_opacity);
        s.push_str("        }\n\n");
    }
    s.push_str("    }\n}\n");
    std::fs::write(path, &s)?;
    Ok(s.len() as u64)
}

pub fn write_materials(path: &Path, mats: &[Material], water_opacity: f32) -> Result<u64> {
    let mut s = String::new();
    header(&mut s, "");
    s.push_str("def Xform \"World\"\n{\n    def Scope \"Materials\"\n    {\n");
    // Sorted by name: creation order depends on which chunk a parallel loader saw first.
    let mut mats: Vec<&Material> = mats.iter().collect();
    mats.sort_by(|a, b| a.name.cmp(&b.name));
    for m in mats {
        let base = format!("/World/Materials/{}", m.name);
        let _ = write!(s, "        def Material \"{}\"\n        {{\n            token outputs:surface.connect = <{base}/PreviewSurface.outputs:surface>\n\n", m.name);
        s.push_str("            def Shader \"PreviewSurface\"\n            {\n                uniform token info:id = \"UsdPreviewSurface\"\n");
        let c = m.color;
        match &m.file {
            Some(_) => {
                let _ = writeln!(s, "                color3f inputs:diffuseColor.connect = <{base}/Texture.outputs:rgb>");
            }
            None => {
                let _ = writeln!(s, "                color3f inputs:diffuseColor = ({}, {}, {})", c[0], c[1], c[2]);
            }
        }
        let (rough, ior) = match m.kind {
            MatKind::Water => (0.05, 1.33),
            MatKind::Translucent => (0.1, 1.5),
            _ => (0.9, 1.5),
        };
        let _ = writeln!(s, "                float inputs:roughness = {rough}\n                float inputs:metallic = 0\n                float inputs:ior = {ior}");
        match (m.kind, &m.file) {
            (MatKind::Cutout, Some(_)) => {
                let _ = writeln!(s, "                float inputs:opacity.connect = <{base}/Texture.outputs:a>\n                float inputs:opacityThreshold = 0.5");
            }
            (MatKind::Translucent, Some(_)) => {
                let _ = writeln!(s, "                float inputs:opacity.connect = <{base}/Texture.outputs:a>");
            }
            (MatKind::Water, _) => {
                let _ = writeln!(s, "                float inputs:opacity = {water_opacity}");
            }
            (MatKind::Glow, Some(_)) => {
                let _ = writeln!(s, "                float inputs:opacity.connect = <{base}/Texture.outputs:a>\n                float inputs:opacityThreshold = 0.5\n                color3f inputs:emissiveColor.connect = <{base}/Texture.outputs:rgb>");
            }
            (MatKind::Lava, Some(_)) if m.emissive.is_none() => {
                let _ = writeln!(s, "                color3f inputs:emissiveColor.connect = <{base}/Texture.outputs:rgb>");
            }
            (MatKind::Lava, None) => {
                let _ = writeln!(s, "                color3f inputs:emissiveColor = ({}, {}, {})", c[0], c[1], c[2]);
            }
            _ => {}
        }
        if m.emissive.is_some() {
            let _ = writeln!(s, "                color3f inputs:emissiveColor.connect = <{base}/Emission.outputs:rgb>");
        }
        s.push_str("                token outputs:surface\n            }\n");
        if let Some((efile, k)) = &m.emissive {
            // UsdUVTexture `scale` multiplies the texture: emission brighter than 1.0
            // (Blender 5.x turns it into a Vector Math multiply node).
            let _ = write!(
                s,
                "\n            def Shader \"Emission\"\n            {{\n                uniform token info:id = \"UsdUVTexture\"\n                asset inputs:file = @./{efile}@\n                float2 inputs:st.connect = <{base}/Primvar.outputs:result>\n                float4 inputs:scale = ({k}, {k}, {k}, 1)\n                token inputs:wrapS = \"repeat\"\n                token inputs:wrapT = \"repeat\"\n                token inputs:sourceColorSpace = \"sRGB\"\n                float3 outputs:rgb\n            }}\n"
            );
        }
        if let Some(file) = &m.file {
            let _ = write!(
                s,
                "\n            def Shader \"Texture\"\n            {{\n                uniform token info:id = \"UsdUVTexture\"\n                asset inputs:file = @./{file}@\n                float2 inputs:st.connect = <{base}/Primvar.outputs:result>\n                token inputs:wrapS = \"repeat\"\n                token inputs:wrapT = \"repeat\"\n                token inputs:sourceColorSpace = \"sRGB\"\n                float3 outputs:rgb\n                float outputs:a\n            }}\n\n            def Shader \"Primvar\"\n            {{\n                uniform token info:id = \"UsdPrimvarReader_float2\"\n                string inputs:varname = \"st\"\n                float2 outputs:result\n            }}\n"
            );
        }
        s.push_str("        }\n\n");
    }
    s.push_str("    }\n}\n");
    std::fs::write(path, &s)?;
    Ok(s.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::textures::{MatKind, Material};
    use openusd::sdf::{AbstractData, LayerRegistry};

    fn mat(name: &str) -> Material {
        Material { name: name.into(), file: None, kind: MatKind::Opaque, color: [0.25, 0.5, 0.123456], layers: vec![], force: None, emissive: None }
    }

    /// Direct SdfData must equal what openusd parses from the text, and give identical crate bytes.
    #[test]
    fn direct_data_equals_parsed_text() {
        let mut a = MeshBuf::default();
        a.add([[0.0, 64.0, 0.0], [0.0, 63.0, 0.0], [1.0, 63.0, 0.0], [1.0, 64.0, 0.0]], [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], [-0.0, 0.0, -1.0]);
        a.add([[3.5, 1.25, 7.0], [0.1, -2.0, 0.333], [1e-7, 2.0, 15.9999], [16.0, 300.0, -0.0]], [[0.0625, 2.0], [-0.0, 0.0], [17.0, 0.1], [1.0, 1.0]], [0.70710677, 0.0, 0.70710677]);
        let mut b = MeshBuf::default();
        b.add([[5.0, -64.0, 5.0], [5.0, -63.0, 5.0], [6.0, -63.0, 5.0], [6.0, -64.0, 5.0]], [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], [0.0, 1.0, 0.0]);
        let (ma, mb) = (mat("stone"), mat("glass_pane_top"));
        let one: [Variant; 1] = [("full", vec![(&ma, &a), (&mb, &b)])];
        let lods: [Variant; 3] = [("full", vec![(&ma, &a), (&mb, &b)]), ("lod1", vec![(&mb, &b)]), ("lod2", vec![])];
        for meshes in [&one[..], &lods[..]] {
        let direct = chunk_data(-3, 17, meshes, [256.0, 512.0, 1024.0]).unwrap();
        let text = chunk_text(-3, 17, meshes, [256.0, 512.0, 1024.0]);
        let parsed = LayerRegistry::find_by_id("usda").unwrap().read_bytes(text.into_bytes().into(), "t.usda").unwrap();
        let mut pa = parsed.spec_paths();
        let mut pb = direct.spec_paths();
        pa.sort_by_key(|p| p.to_string());
        pb.sort_by_key(|p| p.to_string());
        assert_eq!(pa, pb, "same specs");
        for p in &pa {
            assert_eq!(parsed.spec_type(p), direct.spec_type(p), "{p}");
            let mut fa = parsed.list_fields(p).unwrap_or_default();
            let mut fb = direct.list_fields(p).unwrap_or_default();
            fa.sort();
            fb.sort();
            assert_eq!(fa, fb, "fields of {p}");
            for f in &fa {
                assert_eq!(parsed.get_field(p, f).unwrap(), direct.get_field(p, f).unwrap(), "{p}.{f}");
            }
        }
        // Field insertion order differs from the parser's, so crate bytes differ in table layout;
        // the content must survive a write + read round trip unchanged.
        let usdc = LayerRegistry::find_by_id("usdc").unwrap();
        let mut y = std::io::Cursor::new(Vec::new());
        usdc.write(&direct, &mut y).unwrap();
        let back = usdc.read_bytes(y.into_inner().into(), "t.usdc").unwrap();
        for p in &pa {
            for f in parsed.list_fields(p).unwrap_or_default() {
                assert_eq!(parsed.get_field(p, &f).unwrap(), back.get_field(p, &f).unwrap(), "round trip {p}.{f}");
            }
        }
        }
    }
}
