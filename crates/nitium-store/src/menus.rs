//! Cotomet (`.ctmt`) persistence for [`nitium_core::menus::MenuConfig`] (`menus.ctmt`).

use std::fs;
use std::io;

use cotomet::{Member, Scalar, Scope, Tuple, Value};
use nitium_core::menus::{MenuConfig, MenuContext, MenuEntrySpec};

use crate::profile::Profile;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.menus, version: \"0.1.0\")";

fn text_value(value: &str) -> Value {
    Value::Scalar(Scalar::Text(value.to_string()))
}

fn from_scope(body: &Scope) -> MenuConfig {
    let mut config = MenuConfig::default();
    for ctx in MenuContext::ALL {
        let Some(tuple) = body.get_value(ctx.id()).and_then(Value::as_tuple) else {
            continue;
        };
        let items: Vec<MenuEntrySpec> = tuple
            .unnamed()
            .filter_map(Value::as_str)
            .filter_map(MenuEntrySpec::from_token)
            .collect();
        config.set_items(ctx, items);
    }
    config
}

fn to_scope(config: &MenuConfig) -> Scope {
    let entries = MenuContext::ALL.into_iter().map(|ctx| {
        let values: Vec<Value> = config
            .items(ctx)
            .iter()
            .map(|item| text_value(item.to_token()))
            .collect();
        (
            ctx.id().to_string(),
            Member::Value(Value::Tuple(Tuple::from_unnamed(values))),
        )
    });
    Scope::from_entries(entries)
}

/// Loads `<profile>/menus.ctmt`, falling back to [`MenuConfig::default`] when missing or corrupt.
pub fn load_menu_config(profile: &Profile) -> MenuConfig {
    let path = profile.menus_path();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return MenuConfig::default(),
        Err(err) => {
            eprintln!("nitium-store: cannot read {}: {err}", path.display());
            return MenuConfig::default();
        }
    };
    match cotomet::parse_document(&text) {
        Ok(doc) => from_scope(&doc.body),
        Err(err) => {
            let aside = storage::move_aside_corrupt(&path);
            eprintln!(
                "nitium-store: {} is corrupt ({err}); moving it to {}",
                path.display(),
                aside.display()
            );
            MenuConfig::default()
        }
    }
}

/// Saves `config` to `<profile>/menus.ctmt`.
pub fn save_menu_config(profile: &Profile, config: &MenuConfig) -> io::Result<()> {
    let scope = to_scope(config);
    let rendered = format!("{FILE_HEADER}\n\n{}\n", cotomet::print_scope(&scope));
    storage::save_text(&profile.menus_path(), &rendered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nitium_core::menus::MenuCommand;
    use std::path::PathBuf;

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nitium-menus-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_file_returns_defaults() {
        let profile = Profile::from_dir(scratch_dir("missing"));
        assert_eq!(load_menu_config(&profile), MenuConfig::default());
    }

    #[test]
    fn round_trip_custom_layouts() {
        let profile = Profile::from_dir(scratch_dir("roundtrip"));
        let mut config = MenuConfig::default();
        config.set_items(
            MenuContext::Link,
            vec![
                MenuEntrySpec::Command(MenuCommand::OpenLinkNewWindow),
                MenuEntrySpec::Separator,
                MenuEntrySpec::Command(MenuCommand::CopyLink),
            ],
        );
        config.set_items(
            MenuContext::Tab,
            vec![
                MenuEntrySpec::Command(MenuCommand::TabOpenNewWindow),
                MenuEntrySpec::Command(MenuCommand::TabClose),
            ],
        );

        save_menu_config(&profile, &config).unwrap();
        let loaded = load_menu_config(&profile);
        assert_eq!(loaded, config);
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let profile = Profile::from_dir(scratch_dir("corrupt"));
        let path = profile.menus_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "this is [[[ not valid cotomet").unwrap();

        let loaded = load_menu_config(&profile);
        assert_eq!(loaded, MenuConfig::default());
        assert!(!path.exists());
    }
}
