//! Workspace definitions and persistence (`workspaces/<id>.tmt`, Tomet format).

mod codec;
mod tree;

use std::fs;
use std::io;

use crate::profile::Profile;
use crate::session::{self, DEFAULT_WORKSPACE_ID};
use crate::storage;

pub use codec::{encode_workspace_tmt, parse_workspace_tmt};
pub use tree::{PinnedTreeEntry, Workspace, WorkspaceNode};

pub const DEFAULT_WORKSPACE_NAME: &str = "Default";

/// Ordered list of workspaces with a guaranteed non-empty active selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspaces {
    items: Vec<Workspace>,
    active_id: String,
}

impl Default for Workspaces {
    fn default() -> Self {
        Self {
            items: vec![Workspace {
                id: DEFAULT_WORKSPACE_ID.to_string(),
                name: "Default".to_string(),
                icon: None,
                color: None,
                items: Vec::new(),
            }],
            active_id: DEFAULT_WORKSPACE_ID.to_string(),
        }
    }
}

impl Workspaces {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads workspaces from `<profile>/workspaces/*.tmt`, ordered by most-recently-used
    /// timestamp from `session.db` (ties broken by case-insensitive display name, then ID).
    /// Corrupt `.tmt` files are moved aside to `.corrupt`.
    /// Falls back to `Self::default()` if the directory is missing or contains no valid workspaces.
    pub fn load(profile: &Profile) -> Self {
        let dir = profile.workspaces_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                eprintln!("nitium-core: cannot read {}: {err}", dir.display());
                return Self::default();
            }
        };

        let mut loaded = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("tmt") || !path.is_file() {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.is_empty())
            else {
                continue;
            };
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("nitium-core: cannot read {}: {err}", path.display());
                    continue;
                }
            };
            match parse_workspace_tmt(id, &text) {
                Ok(ws) => loaded.push(ws),
                Err(err) => {
                    let aside = storage::move_aside_corrupt(&path);
                    eprintln!(
                        "nitium-core: {} is corrupt ({err}); moving it to {}",
                        path.display(),
                        aside.display()
                    );
                }
            }
        }

        if loaded.is_empty() {
            return Self::default();
        }

        let last_used = session::load_workspace_last_used(profile);
        let any_used = loaded
            .iter()
            .any(|w| last_used.get(&w.id).copied().unwrap_or(0) > 0);
        loaded.sort_by(|a, b| {
            let ta = last_used.get(&a.id).copied().unwrap_or(0);
            let tb = last_used.get(&b.id).copied().unwrap_or(0);
            tb.cmp(&ta)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        let active_id = if any_used {
            loaded[0].id.clone()
        } else if loaded.iter().any(|w| w.id == DEFAULT_WORKSPACE_ID) {
            DEFAULT_WORKSPACE_ID.to_string()
        } else {
            loaded[0].id.clone()
        };

        Self {
            items: loaded,
            active_id,
        }
    }

    /// Saves a single workspace `id` as `<profile>/workspaces/<id>.tmt`.
    pub fn save_workspace(&self, profile: &Profile, id: &str) -> io::Result<()> {
        let Some(ws) = self.get(id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("workspace `{id}` not found"),
            ));
        };
        let text = encode_workspace_tmt(ws);
        storage::save_text(&profile.workspace_path(id), &text)
    }

    /// Removes `<profile>/workspaces/<id>.tmt`, treating `NotFound` as `Ok(())`.
    pub fn delete_workspace_file(profile: &Profile, id: &str) -> io::Result<()> {
        match fs::remove_file(profile.workspace_path(id)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub fn list(&self) -> &[Workspace] {
        &self.items
    }

    pub fn active(&self) -> &Workspace {
        self.get(&self.active_id).unwrap_or(&self.items[0])
    }

    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    pub fn active_index(&self) -> usize {
        self.items
            .iter()
            .position(|w| w.id == self.active_id)
            .unwrap_or(0)
    }

    pub fn get(&self, id: &str) -> Option<&Workspace> {
        self.items.iter().find(|w| w.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Workspace> {
        self.items.iter_mut().find(|w| w.id == id)
    }

    /// Creates a new workspace with `name` (or `"Workspace N"` when blank),
    /// assigns an immutable timestamp ID (`YYYYMMDD-HHMMSS-<4hex>`), inserts it
    /// at the front (most recently used), and returns it.
    pub fn create(&mut self, name: &str) -> &Workspace {
        let trimmed = name.trim();
        let display_name = if trimmed.is_empty() {
            self.next_default_name()
        } else {
            trimmed.to_string()
        };
        let now_unix = nitium_core::unix_now();
        let id = nitium_core::id::generate_id(now_unix, |candidate| self.has_id(candidate));
        self.items.insert(
            0,
            Workspace {
                id,
                name: display_name,
                icon: None,
                color: None,
                items: Vec::new(),
            },
        );
        &self.items[0]
    }

    /// Renames workspace `id` to the trimmed `name` if non-empty.
    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(ws) = self.items.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        ws.name = trimmed.to_string();
        true
    }

    /// Removes workspace `id` if more than one workspace exists.
    /// Switches the active workspace to an adjacent one when removing the active workspace,
    /// returning `Some(active_id)` after removal.
    pub fn remove(&mut self, id: &str) -> Option<String> {
        if self.items.len() <= 1 {
            return None;
        }
        let index = self.items.iter().position(|w| w.id == id)?;
        self.items.remove(index);
        if self.active_id == id {
            let next_index = index.min(self.items.len() - 1);
            self.active_id = self.items[next_index].id.clone();
        }
        Some(self.active_id.clone())
    }

    /// Selects workspace `id` as active if it exists and promotes it to the front (MRU).
    pub fn select(&mut self, id: &str) -> bool {
        let Some(index) = self.items.iter().position(|w| w.id == id) else {
            return false;
        };
        if index != 0 {
            let item = self.items.remove(index);
            self.items.insert(0, item);
        }
        self.active_id = id.to_string();
        true
    }

    /// Returns the workspace ID at `(active + delta) mod len` when multiple workspaces exist.
    pub fn relative_id(&self, delta: isize) -> Option<&str> {
        if self.items.len() <= 1 {
            return None;
        }
        let count = self.items.len() as isize;
        let active = self.active_index() as isize;
        let next = (active + delta).rem_euclid(count) as usize;
        self.items.get(next).map(|w| w.id.as_str())
    }

    fn next_default_name(&self) -> String {
        let mut n = 1usize;
        loop {
            let candidate = format!("Workspace {n}");
            if !self.items.iter().any(|w| w.name == candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    fn has_id(&self, id: &str) -> bool {
        self.items.iter().any(|w| w.id == id)
    }
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn default_has_single_default_workspace() {
        let ws = Workspaces::default();
        assert_eq!(ws.list().len(), 1);
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.active_index(), 0);
        assert_eq!(ws.active().name, "Default");
        assert_eq!(ws.get(DEFAULT_WORKSPACE_ID), Some(ws.active()));
        assert_eq!(ws.relative_id(1), None);
        assert_eq!(ws.relative_id(-1), None);
    }

    #[test]
    fn create_generates_timestamp_id_and_handles_blank_and_collisions() {
        let mut ws = Workspaces::new();

        let work_id = ws.create("  My Work!  ").id.clone();
        assert_eq!(ws.get(&work_id).unwrap().name, "My Work!");
        assert!(crate::notes::is_valid_note_id(&work_id));

        // Duplicate name gets a distinct immutable ID.
        let work_dup_id = ws.create("My Work!").id.clone();
        assert_ne!(work_dup_id, work_id);
        assert!(crate::notes::is_valid_note_id(&work_dup_id));

        // Empty/whitespace name generates "Workspace N".
        let auto1_id = ws.create("   ").id.clone();
        assert_eq!(ws.get(&auto1_id).unwrap().name, "Workspace 1");

        // Non-ASCII name works with an immutable ASCII ID.
        let non_ascii_id = ws.create("仕事").id.clone();
        assert_eq!(ws.get(&non_ascii_id).unwrap().name, "仕事");
        assert!(crate::notes::is_valid_note_id(&non_ascii_id));

        // Next blank name picks next unused Workspace N.
        let auto2_id = ws.create("").id.clone();
        assert_eq!(ws.get(&auto2_id).unwrap().name, "Workspace 2");

        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
    }

    #[test]
    fn rename_requires_non_empty_name_and_existing_id() {
        let mut ws = Workspaces::new();
        let id = ws.create("Research").id.clone();

        assert!(!ws.rename(&id, "   "));
        assert!(!ws.rename("missing", "New Name"));
        assert!(ws.rename(&id, "  Deep Research  "));
        assert_eq!(ws.get(&id).unwrap().name, "Deep Research");
    }

    #[test]
    fn select_promotes_to_front_and_relative_navigation_wraps_around() {
        let mut ws = Workspaces::new();
        let b = ws.create("Beta").id.clone();
        let c = ws.create("Gamma").id.clone();
        // Items are [c, b, default] because create inserts at front.

        assert!(!ws.select("unknown"));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.relative_id(1), Some(c.as_str()));
        assert_eq!(ws.relative_id(-1), Some(b.as_str()));

        // Selecting promotes `c` to index 0.
        assert!(ws.select(&c));
        assert_eq!(ws.active_index(), 0);
        assert_eq!(ws.relative_id(1), Some(b.as_str()));
        assert_eq!(ws.relative_id(-1), Some(DEFAULT_WORKSPACE_ID));
    }

    #[test]
    fn remove_keeps_at_least_one_and_switches_adjacent_when_active() {
        let mut ws = Workspaces::new();
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), None);

        let b = ws.create("B").id.clone();
        let c = ws.create("C").id.clone();
        assert_eq!(ws.remove("nonexistent"), None);

        // Removing inactive workspace keeps current active.
        assert!(ws.select(&b));
        assert_eq!(ws.remove(&c), Some(b.clone()));
        assert_eq!(ws.active_id(), b);

        // Removing active falls back to remaining workspace.
        assert_eq!(ws.remove(&b), Some(DEFAULT_WORKSPACE_ID.to_string()));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.list().len(), 1);

        // Cannot remove the last remaining workspace.
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), None);

        // Removing active picks the remaining workspace.
        let next = ws.create("Next").id.clone();
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), Some(next.clone()));
        assert_eq!(ws.active_id(), next);
    }

    #[test]
    fn tmt_round_trip_with_nested_folders_and_no_braces() {
        let original = Workspace {
            id: "dev".to_string(),
            name: "Dev & Docs".to_string(),
            icon: Some("code".to_string()),
            color: Some("#3b82f6".to_string()),
            items: vec![
                WorkspaceNode::Bookmark {
                    url: "https://doc.rust-lang.org/std/".to_string(),
                    title: Some("Rust Std".to_string()),
                    note: Some("Core docs".to_string()),
                    icon: Some("book".to_string()),
                    color: Some("#dea584".to_string()),
                },
                WorkspaceNode::Folder {
                    name: "Empty".to_string(),
                    icon: None,
                    color: None,
                    open: false,
                    children: vec![],
                },
                WorkspaceNode::Folder {
                    name: "Projects".to_string(),
                    icon: Some("folder".to_string()),
                    color: Some("#22c55e".to_string()),
                    open: true,
                    children: vec![
                        WorkspaceNode::Bookmark {
                            url: "https://github.com".to_string(),
                            title: None,
                            note: None,
                            icon: None,
                            color: None,
                        },
                        WorkspaceNode::Folder {
                            name: "Deep".to_string(),
                            icon: Some("layers".to_string()),
                            color: None,
                            open: false,
                            children: vec![WorkspaceNode::Bookmark {
                                url: "https://servo.org".to_string(),
                                title: None,
                                note: None,
                                icon: Some("globe".to_string()),
                                color: Some("#ef4444".to_string()),
                            }],
                        },
                    ],
                },
            ],
        };

        let encoded = encode_workspace_tmt(&original);
        assert!(!encoded.contains("@folder"), "unexpected `@folder` in:\n{encoded}");
        assert!(encoded.contains("=[Projects]"), "missing section in:\n{encoded}");
        assert!(encoded.contains("==[Deep]"), "missing subsection in:\n{encoded}");
        assert!(encoded.contains("open: true"), "missing open flag in:\n{encoded}");
        assert_eq!(
            encoded,
            concat!(
                "::kind(nitium.workspace, version: 0.1.0)\n",
                "::meta(name: \"Dev & Docs\", icon: code, color: #3b82f6)\n",
                "\n",
                "@bookmark[Rust Std](\"https://doc.rust-lang.org/std/\", note: \"Core docs\", icon: book, color: #dea584)\n",
                "\n",
                "=[Empty]\n",
                "\n",
                "=[Projects](icon: folder, color: #22c55e, open: true)\n",
                "\n",
                "@bookmark(\"https://github.com\")\n",
                "\n",
                "==[Deep](icon: layers)\n",
                "\n",
                "@bookmark(\"https://servo.org\", icon: globe, color: #ef4444)\n",
            ),
            "compact layout"
        );
        assert_eq!(encoded.matches("open:").count(), 1, "closed folders carry no flag:\n{encoded}");

        let decoded = parse_workspace_tmt("dev", &encoded).expect("parse round-trip");
        assert_eq!(decoded, original);
    }

    #[test]
    fn bookmarks_are_written_one_per_line_with_title_as_content() {
        let bookmark = |url: &str, title: Option<&str>| WorkspaceNode::Bookmark {
            url: url.to_string(),
            title: title.map(str::to_string),
            note: None,
            icon: None,
            color: None,
        };
        let ws = Workspace {
            id: "w".to_string(),
            name: "W".to_string(),
            icon: None,
            color: None,
            items: vec![
                bookmark("https://a.example/", Some("Rust [Std] @docs *x* \"q\"")),
                bookmark("https://b.example/", None),
                bookmark("https://c.example/", Some("C")),
            ],
        };
        let encoded = encode_workspace_tmt(&ws);
        let body: Vec<&str> = encoded.lines().skip(3).collect();
        assert_eq!(body.len(), 3, "one line per bookmark, no blank lines:\n{encoded}");
        assert!(body.iter().all(|line| line.starts_with("@bookmark")), "{encoded}");
        assert!(body[2].starts_with("@bookmark[C](\"https://c.example/\")"), "{encoded}");
        assert_eq!(parse_workspace_tmt("w", &encoded).expect("parse"), ws);

        // Files written before the title moved into the content still read.
        let old = "::kind(nitium.workspace, version: 0.1.0)\n::meta(name: W)\n\n@bookmark(\"https://a.example/\", title: Old)\n";
        let parsed = parse_workspace_tmt("w", old).expect("parse old");
        assert!(matches!(
            &parsed.items[0],
            WorkspaceNode::Bookmark { title: Some(t), .. } if t == "Old"
        ));
    }

    #[test]
    fn folders_start_closed_and_open_state_toggles_by_path() {
        let text = "::kind(nitium.workspace, version: 0.1.0)\n::meta(name: W)\n\n=[A]\n\n==[B](open: true)\n\n=[C](open: false)\n";
        let mut ws = parse_workspace_tmt("w", text).expect("parse");
        assert_eq!(ws.is_folder_open("A"), Some(false));
        assert_eq!(ws.is_folder_open("A/B"), Some(true));
        assert_eq!(ws.is_folder_open("C"), Some(false));
        assert_eq!(ws.is_folder_open("missing"), None);

        assert!(ws.set_folder_open("A", true));
        assert!(!ws.set_folder_open("A", true), "unchanged state reports no change");
        assert!(ws.set_folder_open("A/B", false));
        assert!(!ws.set_folder_open("A/missing", true));
        assert_eq!(ws.is_folder_open("A"), Some(true));
        assert_eq!(ws.is_folder_open("A/B"), Some(false));

        // Moving and renaming keep the folder's own state.
        let new_path = ws.move_folder("A", None).unwrap_or_else(|| "A".to_string());
        assert!(ws.rename_folder(&new_path, "Renamed"));
        assert_eq!(ws.is_folder_open("Renamed"), Some(true));
    }

    #[test]
    fn parses_hand_edited_consecutive_and_blank_separated_elements() {
        let src = r##"::kind(nitium.workspace, version: "0.1.0")
::meta(name: "Hand Edited", icon: star, color: "#f59e0b")

@bookmark("https://one.example/#sec", icon: link)
@bookmark("https://two.example/")

@bookmark("https://three.example/")

= [Work](icon: briefcase)

@bookmark("https://four.example/")
@bookmark("about:blank")
"##;

        let ws = parse_workspace_tmt("hand", src).expect("parse hand-edited");
        assert_eq!(ws.id, "hand");
        assert_eq!(ws.name, "Hand Edited");
        assert_eq!(ws.icon.as_deref(), Some("star"));
        assert_eq!(ws.color.as_deref(), Some("#f59e0b"));
        assert_eq!(
            ws.items,
            vec![
                WorkspaceNode::Bookmark {
                    url: "https://one.example/".to_string(),
                    title: None,
                    note: None,
                    icon: Some("link".to_string()),
                    color: None,
                },
                WorkspaceNode::Bookmark {
                    url: "https://two.example/".to_string(),
                    title: None,
                    note: None,
                    icon: None,
                    color: None,
                },
                WorkspaceNode::Bookmark {
                    url: "https://three.example/".to_string(),
                    title: None,
                    note: None,
                    icon: None,
                    color: None,
                },
                WorkspaceNode::Folder {
                    name: "Work".to_string(),
                    icon: Some("briefcase".to_string()),
                    color: None,
                    open: false,
                    children: vec![WorkspaceNode::Bookmark {
                        url: "https://four.example/".to_string(),
                        title: None,
                        note: None,
                        icon: None,
                        color: None,
                    }],
                },
            ]
        );
    }

    #[test]
    fn load_sorts_by_mru_then_name_moves_corrupt_aside_and_saves_deletes() {
        let profile = Profile::from_dir(scratch_dir("workspaces-io"));

        let mut ws = Workspaces::new();
        let dev_id = ws.create("Dev").id.clone();
        let alpha_id = ws.create("Alpha").id.clone();
        ws.get_mut(&dev_id)
            .unwrap()
            .add_pinned("https://rust-lang.org/#top");

        ws.save_workspace(&profile, DEFAULT_WORKSPACE_ID)
            .expect("save default");
        ws.save_workspace(&profile, &dev_id).expect("save dev");
        ws.save_workspace(&profile, &alpha_id).expect("save alpha");

        // Record MRU order: alpha -> dev (most recent).
        session::touch_workspace_used(&profile, &alpha_id).expect("touch alpha");
        session::touch_workspace_used(&profile, &dev_id).expect("touch dev");

        // Write a corrupt `.tmt` file (unclosed `[` content).
        let corrupt_path = profile.workspace_path("broken");
        fs::write(&corrupt_path, "@folder(\"Broken\")[\n").expect("write corrupt");
        // Write a non-`.tmt` file that should be ignored.
        fs::write(profile.workspaces_dir().join("notes.txt"), "ignored").expect("write notes");

        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec![dev_id.as_str(), alpha_id.as_str(), DEFAULT_WORKSPACE_ID]);
        assert_eq!(loaded.active_id(), dev_id);
        assert_eq!(
            loaded.get(&dev_id).unwrap().pinned_urls(),
            vec!["https://rust-lang.org/"]
        );

        assert!(!corrupt_path.exists());
        assert!(profile.workspaces_dir().join("broken.tmt.corrupt").exists());

        Workspaces::delete_workspace_file(&profile, &alpha_id).expect("delete alpha");
        assert!(!profile.workspace_path(&alpha_id).exists());
        // Deleting again succeeds (NotFound -> Ok).
        Workspaces::delete_workspace_file(&profile, &alpha_id).expect("delete missing");
    }

    #[test]
    fn load_missing_dir_returns_default_and_untouched_sorts_by_name() {
        let missing_profile = Profile::from_dir(scratch_dir("workspaces-missing").join("nope"));
        assert_eq!(Workspaces::load(&missing_profile), Workspaces::default());

        let profile = Profile::from_dir(scratch_dir("workspaces-no-default"));
        let mut ws = Workspaces::new();
        let beta = ws.create("Beta").id.clone();
        let alpha = ws.create("Alpha").id.clone();
        ws.remove(DEFAULT_WORKSPACE_ID);
        ws.save_workspace(&profile, &beta).expect("save beta");
        ws.save_workspace(&profile, &alpha).expect("save alpha");

        let loaded = Workspaces::load(&profile);
        let ids: Vec<&str> = loaded.list().iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec![alpha.as_str(), beta.as_str()]);
        assert_eq!(loaded.active_id(), alpha);

        let fallback_name = parse_workspace_tmt("custom", "::meta(name: \"  \")\n").unwrap();
        assert_eq!(fallback_name.name, "custom");
        let no_meta = parse_workspace_tmt("bare", "").unwrap();
        assert_eq!(no_meta.name, "bare");
    }

    #[test]
    fn pinned_urls_add_and_remove_work_recursively_with_dedup_and_fragments() {
        let mut ws = Workspace {
            id: "dev".to_string(),
            name: "Dev".to_string(),
            icon: None,
            color: None,
            items: vec![WorkspaceNode::Folder {
                name: "Docs".to_string(),
                icon: None,
                color: None,
                open: false,
                children: vec![
                    WorkspaceNode::Bookmark {
                        url: "https://example.com/a#one".to_string(),
                        title: None,
                        note: None,
                        icon: None,
                        color: None,
                    },
                    WorkspaceNode::Bookmark {
                        url: "https://example.com/a#two".to_string(),
                        title: None,
                        note: None,
                        icon: None,
                        color: None,
                    },
                ],
            }],
        };

        assert_eq!(ws.pinned_urls(), vec!["https://example.com/a"]);
        assert!(!ws.add_pinned("about:blank"));
        assert!(!ws.add_pinned("https://example.com/a#other"));
        assert!(ws.add_pinned("https://example.com/b#frag"));
        assert_eq!(
            ws.pinned_urls(),
            vec!["https://example.com/a", "https://example.com/b"]
        );

        assert!(!ws.remove_pinned("https://example.com/missing"));
        assert!(ws.remove_pinned("https://example.com/a#different"));
        assert_eq!(ws.pinned_urls(), vec!["https://example.com/b"]);
    }
}
