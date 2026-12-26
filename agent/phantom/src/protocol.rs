//! Shared agent metadata type and platform helpers (Native Wire v3 only).

use std::path::Path;

pub use red_cell_common::agent_protocol::AgentMetadata;

/// Best-effort executable name for process listings.
#[must_use]
pub fn executable_name(path: &Path) -> String {
    path.file_name()
        .and_then(|value| value.to_str())
        .map_or_else(|| path.display().to_string(), String::from)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::executable_name;

    #[test]
    fn executable_name_uses_leaf_name_when_available() {
        assert_eq!(executable_name(Path::new("/usr/bin/bash")), "bash");
    }
}
