//! The user's runtime recipes, `~/.yard/runtimes/<key>.toml` (runtimes spec §5): read the
//! same way by yardd and the shims. Only `*.toml` files directly in `runtimes/` are recipes;
//! `runtimes/php/` holds PHP build files (§10.3).

use super::Origin;
use super::recipe::{RecipeError, RuntimeRecipe, parse_runtime_recipe};
use super::resolve::Read;
use crate::Paths;
use crate::services::engines::LoadOptions;

/// Every `*.toml` name `list` gives for `paths.runtimes_dir()`, in file-name order, parsed as
/// a user recipe. A file `read` finds nothing at (gone since the listing) is skipped; one it
/// cannot read is an error for that file, with no line.
pub fn read(
    paths: &Paths,
    list: &dyn Fn(&std::path::Path) -> Vec<String>,
    read: Read,
    opts: &LoadOptions,
) -> Vec<Result<RuntimeRecipe, RecipeError>> {
    let dir = paths.runtimes_dir();
    let mut names: Vec<String> =
        list(&dir).into_iter().filter(|n| n.ends_with(".toml") && !n.starts_with('.')).collect();
    names.sort();
    names
        .into_iter()
        .filter_map(|name| {
            let file = dir.join(&name);
            match read(&file)? {
                Ok(text) => Some(parse_runtime_recipe(&text, &file, Origin::User(file.clone()), opts)),
                Err(e) => Some(Err(RecipeError { file, line: None, message: e.message })),
            }
        })
        .collect()
}
