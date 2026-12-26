// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Paths that are not on this computer (servers, archives, plugins) are
//! `/`-separated everywhere, also on Windows, where `Path` joins with `\`.

use std::{borrow::Cow, path::Path};

/// `path` as text with `/` between its parts. For showing and saving; a name
/// that is not Unicode is not kept exactly.
pub fn slashes(path: &Path) -> Cow<'_, str> {
    let text = path.to_string_lossy();
    if cfg!(windows) && text.contains('\\') {
        text.replace('\\', "/").into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_paths() {
        assert_eq!(
            slashes(&Path::new("/srv").join("a b").join("c")),
            "/srv/a b/c"
        );
        #[cfg(unix)]
        assert_eq!(slashes(Path::new("/a\\b")), "/a\\b", "a name on Unix");
    }
}
