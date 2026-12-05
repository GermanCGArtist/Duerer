//! Global block-state interning. Every distinct (name, properties) pair gets a u16 id.
//! Id 0 is always `minecraft:air`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlockState {
    /// Fully qualified name, e.g. `minecraft:oak_stairs`.
    pub name: String,
    /// Sorted by key.
    pub props: Vec<(String, String)>,
}

impl BlockState {
    pub fn prop(&self, k: &str) -> Option<&str> {
        self.props.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    /// Name without the `minecraft:` namespace.
    pub fn short_name(&self) -> &str {
        self.name.strip_prefix("minecraft:").unwrap_or(&self.name)
    }
    pub fn key(&self) -> String {
        if self.props.is_empty() {
            self.name.clone()
        } else {
            let p: Vec<String> = self.props.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!("{}[{}]", self.name, p.join(","))
        }
    }
}

#[derive(Default)]
struct Inner {
    map: HashMap<BlockState, u16>,
    list: Vec<Arc<BlockState>>,
}

pub struct Registry {
    inner: Mutex<Inner>,
    /// Biome ids; 0 = unknown ("").
    biomes: Mutex<(HashMap<String, u16>, Vec<String>)>,
}

pub const AIR: u16 = 0;

impl Registry {
    pub fn new() -> Self {
        let r = Registry { inner: Mutex::new(Inner::default()), biomes: Mutex::new((HashMap::from([(String::new(), 0)]), vec![String::new()])) };
        let id = r.intern(BlockState { name: "minecraft:air".into(), props: vec![] });
        debug_assert_eq!(id, AIR);
        r
    }

    pub fn intern(&self, mut s: BlockState) -> u16 {
        s.props.sort();
        // Normalise the trivially-equivalent air variants to plain air.
        if s.name == "minecraft:cave_air" || s.name == "minecraft:void_air" {
            return AIR;
        }
        let mut g = self.inner.lock().unwrap();
        if let Some(&id) = g.map.get(&s) {
            return id;
        }
        let id = g.list.len();
        assert!(id < u16::MAX as usize, "more than 65535 distinct block states");
        let id = id as u16;
        g.list.push(Arc::new(s.clone()));
        g.map.insert(s, id);
        id
    }

    #[cfg(test)] // test helper
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().list.len()
    }

    #[cfg(test)] // test helper
    pub fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().list.is_empty()
    }

    #[cfg(test)] // test helper
    pub fn get(&self, id: u16) -> Arc<BlockState> {
        self.inner.lock().unwrap().list[id as usize].clone()
    }

    pub fn intern_biome(&self, name: &str) -> u16 {
        let mut g = self.biomes.lock().unwrap();
        if let Some(&id) = g.0.get(name) {
            return id;
        }
        let id = g.1.len() as u16;
        g.1.push(name.to_string());
        g.0.insert(name.to_string(), id);
        id
    }

    pub fn biome_names(&self) -> Vec<String> {
        self.biomes.lock().unwrap().1.clone()
    }

    pub fn snapshot(&self) -> Vec<Arc<BlockState>> {
        self.inner.lock().unwrap().list.clone()
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}
