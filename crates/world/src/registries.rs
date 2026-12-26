//! Registry lookups generated from the official `registries.json` dump.
//!
//! We need item ids to build creative-mode slots, entity type ids to render
//! mobs sensibly and menu ids for container automation.  The dump is trimmed
//! and embedded by `tools/gen_data.py`; parsing it also exercises our JSON
//! reader at startup.

use std::collections::HashMap;
use std::sync::OnceLock;

use menace_json::Json;

const REGISTRIES_JSON: &str = include_str!("../../../assets/registries.json");

pub struct Registries {
    raw: Json,
}

static REGISTRIES: OnceLock<Registries> = OnceLock::new();

impl Registries {
    pub fn get() -> &'static Registries {
        REGISTRIES.get_or_init(|| Registries {
            raw: Json::parse(REGISTRIES_JSON).expect("embedded registries.json is valid"),
        })
    }

    /// Numeric id of a registry entry, e.g. `id("minecraft:item", "diamond_sword")`.
    pub fn id(&self, registry: &str, name: &str) -> Option<i32> {
        let short = name.trim_start_matches("minecraft:");
        let obj = self.raw.get(registry)?;
        obj.get(short).and_then(|v| v.as_i64()).map(|v| v as i32)
    }

    /// All entries of a registry as `(name, id)`.
    pub fn entries(&self, registry: &str) -> Vec<(String, i32)> {
        let mut out = Vec::new();
        if let Some(Json::Object(map)) = self.raw.get(registry) {
            for (k, v) in map {
                if let Some(id) = v.as_i64() {
                    out.push((k.clone(), id as i32));
                }
            }
        }
        out
    }

    pub fn item_id(&self, name: &str) -> Option<i32> {
        self.id("minecraft:item", name)
    }

    pub fn entity_type_id(&self, name: &str) -> Option<i32> {
        self.id("minecraft:entity_type", name)
    }

    pub fn entity_type_name(&self, id: i32) -> Option<&'static str> {
        static NAMES: OnceLock<HashMap<i32, &'static str>> = OnceLock::new();
        let names = NAMES.get_or_init(|| {
            let mut m = HashMap::new();
            for (name, id) in Registries::get().entries("minecraft:entity_type") {
                // Leak the strings once; the registry is process-global anyway.
                let leaked: &'static str = Box::leak(name.into_boxed_str());
                m.insert(id, leaked);
            }
            m
        });
        names.get(&id).copied()
    }

    pub fn menu_id(&self, name: &str) -> Option<i32> {
        self.id("minecraft:menu", name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ids() {
        let r = Registries::get();
        assert_eq!(r.item_id("stone"), Some(1));
        assert_eq!(r.item_id("minecraft:air"), Some(0));
        assert!(r.item_id("diamond_sword").is_some());
        // protocol ids come straight from the vanilla registry dump
        assert_eq!(r.entity_type_id("player"), Some(122));
        assert_eq!(r.entity_type_id("creeper"), Some(19));
        assert_eq!(r.entity_type_name(19), Some("creeper"));
        assert!(r.entity_type_id("creeper").is_some());
        assert!(r.menu_id("generic_9x3").is_some());
    }

    #[test]
    fn item_registry_is_sane() {
        let items = Registries::get().entries("minecraft:item");
        assert!(items.len() > 1000, "got {} items", items.len());
    }
}
