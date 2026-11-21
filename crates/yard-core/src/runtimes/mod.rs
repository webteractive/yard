//! Runtimes (runtimes spec, `docs/superpowers/specs/2026-11-18-yard-runtimes-design.md`):
//! PHP, Node and Composer behind one contract, each defined by a recipe.

pub mod carried;
pub mod recipe;
pub mod resolve;
pub mod select;
pub mod shim;
pub mod user;
pub mod version;

use recipe::{Driver, RecipeError, RuntimeRecipe, SourceDef};
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;

/// Where a runtime's recipe came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Compiled into Yard (`crates/yard-core/runtimes/`).
    Carried,
    /// The user's file in `~/.yard/runtimes/`.
    User(PathBuf),
}

/// Which code runs a runtime: PHP's driver, Node's fnm source, or the recipe alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Php,
    Node,
    Recipe,
}

/// Where a `.yard` pins a runtime: `php` and `node` at the top level, the rest under
/// `[runtimes]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinKey {
    TopLevel(&'static str),
    Runtimes(String),
}

/// A runtime (runtimes spec §4). Every runtime is a recipe; [`RuntimeKind`] says which code
/// runs it.
pub trait Runtime: Send + Sync + Debug {
    fn key(&self) -> &str;
    /// What it is called (`Composer`).
    fn display(&self) -> &str;
    fn origin(&self) -> &Origin;
    fn kind(&self) -> RuntimeKind;
    /// Its shim names, sorted.
    fn shims(&self) -> Vec<String>;
    fn pin_key(&self) -> PinKey;
    fn pin_files(&self) -> &[String];
    /// Files in a site root that mean the site uses the runtime.
    fn uses_when(&self) -> &[String];
    /// Whether `shim` asks wake.sock for the site's sleeping services before it runs.
    fn wakes(&self, shim: &str) -> bool;
    fn recipe(&self) -> &RuntimeRecipe;
}

/// The one [`Runtime`]: a loaded recipe.
#[derive(Debug, Clone)]
pub struct RecipeRuntime {
    pub recipe: RuntimeRecipe,
}

impl Runtime for RecipeRuntime {
    fn key(&self) -> &str {
        &self.recipe.key
    }

    fn display(&self) -> &str {
        &self.recipe.name
    }

    fn origin(&self) -> &Origin {
        &self.recipe.origin
    }

    fn kind(&self) -> RuntimeKind {
        match (&self.recipe.driver, &self.recipe.source) {
            (Some(Driver::Php), _) => RuntimeKind::Php,
            (None, SourceDef::Fnm) => RuntimeKind::Node,
            _ => RuntimeKind::Recipe,
        }
    }

    fn shims(&self) -> Vec<String> {
        self.recipe.shims.keys().cloned().collect()
    }

    fn pin_key(&self) -> PinKey {
        match self.kind() {
            RuntimeKind::Php => PinKey::TopLevel("php"),
            RuntimeKind::Node => PinKey::TopLevel("node"),
            RuntimeKind::Recipe => PinKey::Runtimes(self.recipe.key.clone()),
        }
    }

    fn pin_files(&self) -> &[String] {
        &self.recipe.pin_files
    }

    fn uses_when(&self) -> &[String] {
        &self.recipe.uses_when
    }

    fn wakes(&self, shim: &str) -> bool {
        self.recipe.shims.get(shim).is_some_and(|s| s.wake.unwrap_or(self.recipe.wake))
    }

    fn recipe(&self) -> &RuntimeRecipe {
        &self.recipe
    }
}

/// Every runtime this Yard knows, by key, and the user's recipes that did not load.
#[derive(Debug, Clone)]
pub struct Runtimes {
    list: Vec<Arc<dyn Runtime>>,
    /// Recipe files that did not load and left no runtime behind.
    errors: Vec<RecipeError>,
    /// Recipe files that did not load while a runtime of their key runs on: the file's last
    /// good version, or the carried recipe it shadowed (spec §5.3).
    stale: BTreeMap<String, RecipeError>,
}

fn runtime(recipe: RuntimeRecipe) -> Arc<dyn Runtime> {
    Arc::new(RecipeRuntime { recipe })
}

impl Runtimes {
    /// The carried recipes alone.
    pub fn carried() -> Runtimes {
        let list = carried::all().into_iter().map(runtime).collect();
        Runtimes { list, errors: Vec::new(), stale: BTreeMap::new() }
    }

    /// The carried recipes with the user's, `user`, one result per file in file-name order
    /// (spec §5.3), as `Engines::with_user` does for engines. A recipe replaces a carried one
    /// with its key (only `composer` can be: the parser refuses `php` and `node`). A file that
    /// does not load keeps its key's last good version from `last_good`, else the carried
    /// recipe it shadowed, else leaves no runtime. A recipe whose shim a recipe loaded before
    /// it already has does not load, naming that one (§5.2). `last_good` becomes this load's
    /// good versions; a key with no file any more is forgotten.
    pub fn with_user(
        user: Vec<Result<RuntimeRecipe, RecipeError>>,
        last_good: &mut BTreeMap<String, RuntimeRecipe>,
    ) -> Runtimes {
        let mut by_key: BTreeMap<String, RuntimeRecipe> =
            carried::all().into_iter().map(|r| (r.key.clone(), r)).collect();
        let mut errors = Vec::new();
        let mut stale = BTreeMap::new();
        let mut kept = BTreeMap::new();
        // Which user recipe owns each shim so far, for the second claim's error.
        let mut owners: BTreeMap<String, String> = BTreeMap::new();
        for result in user {
            let result = result.and_then(|recipe| {
                match recipe.shims.keys().find_map(|n| owners.get(n).map(|o| (n.clone(), o.clone()))) {
                    Some((name, owner)) => Err(RecipeError {
                        file: match &recipe.origin {
                            Origin::User(f) => f.clone(),
                            Origin::Carried => PathBuf::from(format!("{}.toml", recipe.key)),
                        },
                        line: None,
                        message: format!(
                            "shim {name} is the {owner} recipe's already; give this recipe's shim another name"
                        ),
                    }),
                    None => Ok(recipe),
                }
            });
            match result {
                Ok(recipe) => {
                    for name in recipe.shims.keys() {
                        owners.insert(name.clone(), recipe.key.clone());
                    }
                    kept.insert(recipe.key.clone(), recipe.clone());
                    by_key.insert(recipe.key.clone(), recipe);
                }
                Err(e) => {
                    let key = e.file.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
                    if let Some(good) = last_good.get(&key) {
                        for name in good.shims.keys() {
                            owners.entry(name.clone()).or_insert_with(|| key.clone());
                        }
                        kept.insert(key.clone(), good.clone());
                        by_key.insert(key.clone(), good.clone());
                        stale.insert(key, e);
                    } else if by_key.get(&key).is_some_and(|r| r.origin == Origin::Carried) {
                        stale.insert(key, e);
                    } else {
                        errors.push(e);
                    }
                }
            }
        }
        *last_good = kept;
        Runtimes { list: by_key.into_values().map(runtime).collect(), errors, stale }
    }

    /// The recipe files that did not load and left no runtime.
    pub fn errors(&self) -> &[RecipeError] {
        &self.errors
    }

    /// Why `key`'s recipe file did not load, while its runtime runs on an older version.
    pub fn stale(&self, key: &str) -> Option<&RecipeError> {
        self.stale.get(key)
    }

    pub fn get(&self, key: &str) -> Option<&Arc<dyn Runtime>> {
        self.list.iter().find(|r| r.key() == key)
    }

    /// The runtime owning the shim `name`.
    pub fn by_shim(&self, name: &str) -> Option<&Arc<dyn Runtime>> {
        self.list.iter().find(|r| r.recipe().shims.contains_key(name))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Runtime>> {
        self.list.iter()
    }
}

#[cfg(test)]
mod recipe_tests;
