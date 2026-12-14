//! Pure in-memory workspace list: named collections of tabs and active selection.

use crate::session::DEFAULT_WORKSPACE_ID;

/// Metadata for a single browser workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
}

/// Ordered list of open workspaces with a guaranteed non-empty active selection.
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
            }],
            active_id: DEFAULT_WORKSPACE_ID.to_string(),
        }
    }
}

impl Workspaces {
    pub fn new() -> Self {
        Self::default()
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

    /// Creates a new workspace with `name` (or `"Workspace N"` when blank),
    /// assigns a unique slug ID, appends it to the list, and returns it.
    pub fn create(&mut self, name: &str) -> &Workspace {
        let trimmed = name.trim();
        let display_name = if trimmed.is_empty() {
            self.next_default_name()
        } else {
            trimmed.to_string()
        };
        let id = self.unique_slug(&display_name);
        self.items.push(Workspace {
            id,
            name: display_name,
        });
        self.items
            .last()
            .expect("items is non-empty immediately after push")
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

    /// Selects workspace `id` as active if it exists.
    pub fn select(&mut self, id: &str) -> bool {
        if self.items.iter().any(|w| w.id == id) {
            self.active_id = id.to_string();
            true
        } else {
            false
        }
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

    fn unique_slug(&self, name: &str) -> String {
        let base = slugify(name);
        if !base.is_empty() && !self.has_id(&base) {
            return base;
        }
        let prefix = if base.is_empty() { "workspace" } else { &base };
        let mut suffix = if base.is_empty() { 1usize } else { 2usize };
        loop {
            let candidate = format!("{prefix}-{suffix}");
            if !self.has_id(&candidate) {
                return candidate;
            }
            suffix += 1;
        }
    }

    fn has_id(&self, id: &str) -> bool {
        self.items.iter().any(|w| w.id == id)
    }
}

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn create_generates_slug_and_handles_blank_and_collisions() {
        let mut ws = Workspaces::new();

        let work = ws.create("  My Work!  ");
        assert_eq!(work.name, "My Work!");
        assert_eq!(work.id, "my-work");

        // Duplicate name gets numeric suffix.
        let work_dup = ws.create("My Work!");
        assert_eq!(work_dup.id, "my-work-2");

        // Collision with Default gets suffix.
        let default_dup = ws.create("Default");
        assert_eq!(default_dup.id, "default-2");

        // Empty/whitespace name generates "Workspace N".
        let auto1 = ws.create("   ");
        assert_eq!(auto1.name, "Workspace 1");
        assert_eq!(auto1.id, "workspace-1");

        // Non-ASCII / punctuation-only name falls back to workspace-N id.
        let non_ascii = ws.create("仕事");
        assert_eq!(non_ascii.name, "仕事");
        assert_eq!(non_ascii.id, "workspace-2");

        // Next blank name picks next unused Workspace N.
        let auto2 = ws.create("");
        assert_eq!(auto2.name, "Workspace 2");
        assert_eq!(auto2.id, "workspace-2-2");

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
    fn select_and_relative_navigation_wrap_around() {
        let mut ws = Workspaces::new();
        let b = ws.create("Beta").id.clone();
        let c = ws.create("Gamma").id.clone();

        assert!(!ws.select("unknown"));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.relative_id(-1), Some(c.as_str()));
        assert_eq!(ws.relative_id(1), Some(b.as_str()));

        assert!(ws.select(&c));
        assert_eq!(ws.active_index(), 2);
        assert_eq!(ws.relative_id(1), Some(DEFAULT_WORKSPACE_ID));
        assert_eq!(ws.relative_id(-1), Some(b.as_str()));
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

        // Removing active at end falls back to left neighbour.
        assert_eq!(ws.remove(&b), Some(DEFAULT_WORKSPACE_ID.to_string()));
        assert_eq!(ws.active_id(), DEFAULT_WORKSPACE_ID);
        assert_eq!(ws.list().len(), 1);

        // Cannot remove the last remaining workspace.
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), None);

        // Removing active at index 0 picks right neighbour.
        let next = ws.create("Next").id.clone();
        assert_eq!(ws.remove(DEFAULT_WORKSPACE_ID), Some(next.clone()));
        assert_eq!(ws.active_id(), next);
    }
}
