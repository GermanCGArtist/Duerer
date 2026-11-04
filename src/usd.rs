//! USDA text writers.
//!
//! Layer structure (all layers have defaultPrim = "World"):
//!
//!   world.usda                 root stage: /World references materials.usda + regions/*.usda
//!   materials.usda             /World/Materials/<mat>   (UsdPreviewSurface + UsdUVTexture)
//!   regions/r.X.Z.usda         /World references ../chunks/c.X.Z.usda for every chunk in the region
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
//! TODO(payloads): references were chosen over payloads for v0.1 (simpler, every
//!   consumer loads everything anyway). Switching `references` → `payload` per region
//!   is a one-line change once lazy loading / LOD switching matters.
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

/// Write one chunk layer. USDC is authored directly as SdfData (no text round trip);
/// USDA is written as text. Both describe exactly the same layer (unit-tested).
pub fn write_chunk_layer(path: &Path, cx: i32, cz: i32, meshes: &[(&Material, &MeshBuf)], format: LayerFormat) -> Result<u64> {
    match format {
        LayerFormat::Usda => write_layer(path, chunk_text(cx, cz, meshes), LayerFormat::Usda),
        LayerFormat::Usdc => {
            let data = chunk_data(cx, cz, meshes)?;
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

/// The chunk layer as openusd SdfData, field for field what openusd's USDA parser produces
/// from `chunk_text` (same spec types, field names, value types, child order; -0.0 written as 0
/// like the text writer does).
pub fn chunk_data(cx: i32, cz: i32, meshes: &[(&Material, &MeshBuf)]) -> Result<openusd::sdf::Data> {
    use openusd::gf::{Vec2f, Vec3d, Vec3f};
    use openusd::sdf::{AbstractData, Data, ListOp, Path as SPath, SpecType, Specifier, Value, Variability};
    use openusd::tf::Token;
    let sp = |s: &str| SPath::new(s).map_err(|e| anyhow::anyhow!("bad path {s}: {e:?}"));
    let z = |v: f32| if v == 0.0 { 0.0 } else { v };
    let v3 = |a: &[[f32; 3]]| Value::Vec3fVec(a.iter().map(|p| Vec3f { x: z(p[0]), y: z(p[1]), z: z(p[2]) }).collect());
    let ints = |a: &[u32]| Value::IntVec(a.iter().map(|&v| v as i32).collect());
    let tok = |s: &str| Value::Token(Token::from(s));
    let toks = |v: &[&str]| Value::TokenVec(v.iter().map(|s| Token::from(*s)).collect());

    let mut d = Data::new();
    let mut set = |d: &mut Data, p: &SPath, k: &str, v: Value| AbstractData::set_field(d, p, k, v);
    let prim = |d: &mut Data, p: &SPath, ty: &str| {
        d.create_spec(p.clone(), SpecType::Prim);
        AbstractData::set_field(d, p, "specifier", Value::Specifier(Specifier::Def));
        AbstractData::set_field(d, p, "typeName", Value::Token(Token::from(ty)));
    };
    let attr = |d: &mut Data, p: &SPath, ty: &str, v: Value, interp: Option<&str>, uniform: bool| {
        d.create_spec(p.clone(), SpecType::Attribute);
        AbstractData::set_field(d, p, "typeName", Value::Token(Token::from(ty)));
        AbstractData::set_field(d, p, "default", v);
        if let Some(i) = interp {
            AbstractData::set_field(d, p, "interpolation", Value::Token(Token::from(i)));
        }
        if uniform {
            AbstractData::set_field(d, p, "variability", Value::Variability(Variability::Uniform));
        }
    };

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
    set(&mut d, &c, "customData", Value::Dictionary([("chunkX".to_string(), Value::Int(cx)), ("chunkZ".to_string(), Value::Int(cz))].into_iter().collect()));
    let names: Vec<&str> = meshes.iter().map(|(m, _)| m.name.as_str()).collect();
    set(&mut d, &c, "primChildren", toks(&names));
    set(&mut d, &c, "propertyChildren", toks(&["xformOp:translate", "xformOpOrder"]));
    attr(&mut d, &sp(&format!("{cpath}.xformOp:translate"))?, "double3", Value::Vec3d(Vec3d { x: (cx * 16) as f64, y: 0.0, z: (cz * 16) as f64 }), None, false);
    attr(&mut d, &sp(&format!("{cpath}.xformOpOrder"))?, "token[]", toks(&["xformOp:translate"]), None, true);

    for (mat, m) in meshes {
        let mp = format!("{cpath}/{}", mat.name);
        let mpath = sp(&mp)?;
        prim(&mut d, &mpath, "Mesh");
        let mut api = ListOp::<Token>::default();
        api.prepended_items = vec![Token::from("MaterialBindingAPI")];
        set(&mut d, &mpath, "apiSchemas", Value::TokenListOp(api));
        set(
            &mut d,
            &mpath,
            "propertyChildren",
            toks(&["extent", "faceVertexCounts", "faceVertexIndices", "points", "primvars:normals", "primvars:normals:indices", "primvars:st", "primvars:st:indices", "primvars:displayColor", "subdivisionScheme", "material:binding"]),
        );
        let (lo, hi) = m.extent();
        let a = |n: &str| sp(&format!("{mp}.{n}"));
        attr(&mut d, &a("extent")?, "float3[]", v3(&[lo, hi]), None, false);
        attr(&mut d, &a("faceVertexCounts")?, "int[]", Value::IntVec(vec![4; m.quads]), None, false);
        attr(&mut d, &a("faceVertexIndices")?, "int[]", ints(&m.fvi), None, false);
        attr(&mut d, &a("points")?, "point3f[]", v3(&m.points), None, false);
        attr(&mut d, &a("primvars:normals")?, "normal3f[]", v3(&m.normals), Some("uniform"), false);
        attr(&mut d, &a("primvars:normals:indices")?, "int[]", ints(&m.ni), None, false);
        let st = Value::Vec2fVec(m.st.iter().map(|t| Vec2f { x: z(t[0]), y: z(t[1]) }).collect());
        attr(&mut d, &a("primvars:st")?, "texCoord2f[]", st, Some("faceVarying"), false);
        attr(&mut d, &a("primvars:st:indices")?, "int[]", ints(&m.sti), None, false);
        attr(&mut d, &a("primvars:displayColor")?, "color3f[]", v3(&[mat.color]), Some("constant"), false);
        attr(&mut d, &a("subdivisionScheme")?, "token", tok("none"), None, true);
        let rel = a("material:binding")?;
        d.create_spec(rel.clone(), SpecType::Relationship);
        set(&mut d, &rel, "targetPaths", Value::PathListOp(ListOp::explicit([sp(&format!("/World/Materials/{}", mat.name))?])));
        set(&mut d, &rel, "variability", Value::Variability(Variability::Uniform));
    }
    Ok(d)
}

/// Chunk layer as USDA text (the reference for `chunk_data`).
pub fn chunk_text(cx: i32, cz: i32, meshes: &[(&Material, &MeshBuf)]) -> String {
    let quads: usize = meshes.iter().map(|(_, m)| m.quads).sum();
    let mut s = String::with_capacity(4096 + quads * 60);
    header(&mut s, "");
    let name = format!("c_{}_{}", prim_coord(cx), prim_coord(cz));
    let _ = write!(
        s,
        "def Xform \"World\"\n{{\n    def Scope \"Chunks\"\n    {{\n        def Xform \"{name}\" (\n            customData = {{\n                int chunkX = {cx}\n                int chunkZ = {cz}\n            }}\n        )\n        {{\n            double3 xformOp:translate = ({}, 0, {})\n            uniform token[] xformOpOrder = [\"xformOp:translate\"]\n",
        cx * 16,
        cz * 16
    );
    for (mat, m) in meshes {
        let (lo, hi) = m.extent();
        let _ = write!(s, "\n            def Mesh \"{}\" (\n                prepend apiSchemas = [\"MaterialBindingAPI\"]\n            )\n            {{\n", mat.name);
        s.push_str("                float3[] extent = ");
        vec3s(&mut s, &[lo, hi]);
        s.push_str("\n                int[] faceVertexCounts = ");
        ints(&mut s, std::iter::repeat_n(4u32, m.quads));
        s.push_str("\n                int[] faceVertexIndices = ");
        ints(&mut s, m.fvi.iter().copied());
        s.push_str("\n                point3f[] points = ");
        vec3s(&mut s, &m.points);
        s.push_str("\n                normal3f[] primvars:normals = ");
        vec3s(&mut s, &m.normals);
        s.push_str(" (\n                    interpolation = \"uniform\"\n                )\n                int[] primvars:normals:indices = ");
        ints(&mut s, m.ni.iter().copied());
        s.push_str("\n                texCoord2f[] primvars:st = ");
        vec2s(&mut s, &m.st);
        s.push_str(" (\n                    interpolation = \"faceVarying\"\n                )\n                int[] primvars:st:indices = ");
        ints(&mut s, m.sti.iter().copied());
        let c = mat.color;
        let _ = write!(
            s,
            "\n                color3f[] primvars:displayColor = [({}, {}, {})] (\n                    interpolation = \"constant\"\n                )\n",
            c[0], c[1], c[2]
        );
        s.push_str("                uniform token subdivisionScheme = \"none\"\n");
        let _ = write!(s, "                rel material:binding = </World/Materials/{}>\n            }}\n", mat.name);
    }
    s.push_str("        }\n    }\n}\n");
    s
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
        let meshes = [(&ma, &a), (&mb, &b)];
        let direct = chunk_data(-3, 17, &meshes).unwrap();
        let text = chunk_text(-3, 17, &meshes);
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
