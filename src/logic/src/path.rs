//! VFS path normalization: collapse repeated slashes, drop `.`, resolve `..`
//! (clamped at the root) and reject relative/empty/NUL/oversized paths.
//!
//! The normalized result always starts with `/`; the root is `"/"`.

use alloc::string::String;

/// Maximum accepted input path length (bytes). The single source of truth is
/// the user ABI (`snake-user-abi::layout::MAX_PATH`), so user-visible
/// `path_len` limits and VFS normalization cannot drift apart.
pub const MAX_PATH_LEN: usize = snake_user_abi::layout::MAX_PATH;
/// Maximum length of one path component (bytes).
pub const MAX_COMPONENT_LEN: usize = snake_user_abi::layout::MAX_NAME;

/// Why a path was rejected by [`normalize`] / [`split_parent`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathError {
    Empty,
    NotAbsolute,
    TooLong,
    Nul,
    ComponentTooLong,
    NoParent,
    NoFileName,
    NoMemory,
}

impl PathError {
    /// Short human-readable description (also used as the kernel `Error`
    /// detail when the wrapper maps a rejection to `Error::invalid`).
    pub fn describe(&self) -> &'static str {
        match self {
            Self::NoMemory => "vfs: path allocation failed",
            Self::Empty => "vfs: empty path",
            Self::NotAbsolute => "vfs: path must be absolute",
            Self::TooLong => "vfs: path too long",
            Self::Nul => "vfs: path contains NUL",
            Self::ComponentTooLong => "vfs: path component too long",
            Self::NoParent => "vfs: root has no parent",
            Self::NoFileName => "vfs: path has no file name",
        }
    }
}

/// Normalize an absolute path. Returns the canonical absolute path, or the
/// reason it was rejected.
pub fn normalize(path: &str) -> Result<String, PathError> {
    if !path.is_empty() && !path.starts_with('/') {
        return Err(PathError::NotAbsolute);
    }
    resolve("/", path)
}

/// Resolve against a canonical working directory without growing an
/// intermediate concatenation for long paths starting with "..".
pub fn resolve(cwd: &str, path: &str) -> Result<String, PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if path.len() > MAX_PATH_LEN {
        return Err(PathError::TooLong);
    }
    if path.contains('\0') {
        return Err(PathError::Nul);
    }
    let base = if path.starts_with('/') || cwd == "/" {
        ""
    } else {
        cwd
    };
    let mut out = String::new();
    out.try_reserve_exact((base.len() + 1 + path.len()).min(MAX_PATH_LEN))
        .map_err(|_| PathError::NoMemory)?;
    out.push_str(base);
    for comp in path.split('/') {
        match comp {
            "" | "." => {}
            ".." => out.truncate(out.rfind('/').unwrap_or(0)),
            c => {
                if c.len() > MAX_COMPONENT_LEN {
                    return Err(PathError::ComponentTooLong);
                }
                if out.len() + 1 + c.len() > MAX_PATH_LEN {
                    return Err(PathError::TooLong);
                }
                out.push('/');
                out.push_str(c);
            }
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Ok(out)
}

/// Split a normalized, non-root path into `(parent, name)`.
pub fn split_parent(path: &str) -> Result<(&str, &str), PathError> {
    if path == "/" {
        return Err(PathError::NoParent);
    }
    let idx = path.rfind('/').ok_or(PathError::NotAbsolute)?;
    let parent = if idx == 0 { "/" } else { &path[..idx] };
    let name = &path[idx + 1..];
    if name.is_empty() {
        return Err(PathError::NoFileName);
    }
    Ok((parent, name))
}

/// True when normalized path `norm` lies at or below mount point `point`
/// (both absolute and normalized), compared on component boundaries.
pub fn is_under_mount(norm: &str, point: &str) -> bool {
    point == "/"
        || norm == point
        || (norm.starts_with(point) && norm.as_bytes().get(point.len()) == Some(&b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn max_path_matches_user_abi() {
        assert_eq!(MAX_PATH_LEN, snake_user_abi::layout::MAX_PATH);
        assert_eq!(MAX_PATH_LEN, 1024);
    }

    #[test]
    fn relative_paths() {
        assert_eq!(resolve("/tmp/a", "../../../../BIN").unwrap(), "/BIN");
        assert_eq!(resolve("/tmp", "/etc").unwrap(), "/etc");
        assert_eq!(resolve("/tmp", "../.").unwrap(), "/");
        let cwd = "/abc".repeat(MAX_PATH_LEN / 4);
        assert_eq!(resolve(&cwd, "x"), Err(PathError::TooLong));
        assert_eq!(resolve(&cwd, "../abc").unwrap(), cwd);
    }
    #[test]
    fn normalizes_common_paths() {
        assert_eq!(normalize("/").unwrap(), "/");
        assert_eq!(normalize("///").unwrap(), "/");
        assert_eq!(normalize("/a/b").unwrap(), "/a/b");
        assert_eq!(normalize("/a//b/./c").unwrap(), "/a/b/c");
        assert_eq!(normalize("/a/b/../c").unwrap(), "/a/c");
        assert_eq!(normalize("/a/../../b").unwrap(), "/b");
        assert_eq!(normalize("/..").unwrap(), "/");
        assert_eq!(normalize("/.").unwrap(), "/");
        assert_eq!(normalize("/docs/readme.txt").unwrap(), "/docs/readme.txt");
    }

    #[test]
    fn utf8_components_pop_on_byte_boundaries() {
        let path = normalize("/目录/临时/.././程序//").unwrap();
        assert_eq!(path, "/目录/程序");
        assert_eq!(normalize(&path).unwrap(), path);
        assert_eq!(normalize("/目录/../../..").unwrap(), "/");
        let long = format!("/{}", "界".repeat(86));
        assert_eq!(normalize(&long), Err(PathError::ComponentTooLong));
    }

    #[test]
    fn rejects_bad_paths() {
        assert_eq!(normalize(""), Err(PathError::Empty));
        assert_eq!(normalize("relative/path"), Err(PathError::NotAbsolute));
        assert_eq!(normalize("/a\0b"), Err(PathError::Nul));
        let long = "/".to_string() + &"a".repeat(MAX_PATH_LEN);
        assert_eq!(normalize(&long), Err(PathError::TooLong));
        let component = "/".to_string() + &"a".repeat(MAX_COMPONENT_LEN + 1);
        assert_eq!(normalize(&component), Err(PathError::ComponentTooLong));
        // Exactly at the limits is accepted.
        let ok_component = "/".to_string() + &"a".repeat(MAX_COMPONENT_LEN);
        assert_eq!(
            normalize(&ok_component).unwrap().len(),
            MAX_COMPONENT_LEN + 1
        );
        // 1 + 255 + 1 + 255 + 1 + 255 + 1 + 255 = MAX_PATH_LEN bytes.
        let ok_len = alloc::format!(
            "/{}/{}/{}/{}",
            "a".repeat(255),
            "b".repeat(255),
            "c".repeat(255),
            "d".repeat(255)
        );
        assert_eq!(ok_len.len(), MAX_PATH_LEN);
        assert_eq!(normalize(&ok_len).unwrap(), ok_len);
    }

    #[test]
    fn splits_parent_and_name() {
        assert_eq!(split_parent("/a"), Ok(("/", "a")));
        assert_eq!(split_parent("/a/b"), Ok(("/a", "b")));
        assert_eq!(split_parent("/a/b/c.txt"), Ok(("/a/b", "c.txt")));
        assert_eq!(split_parent("/"), Err(PathError::NoParent));
        assert_eq!(split_parent("a"), Err(PathError::NotAbsolute));
        assert_eq!(split_parent("/a/"), Err(PathError::NoFileName));
    }

    #[test]
    fn mount_prefix_matches_on_component_boundaries() {
        assert!(is_under_mount("/", "/"));
        assert!(is_under_mount("/a", "/"));
        assert!(is_under_mount("/mnt/data", "/mnt/data"));
        assert!(is_under_mount("/mnt/data/file", "/mnt/data"));
        assert!(!is_under_mount("/mnt/database", "/mnt/data"));
        assert!(!is_under_mount("/mnt", "/mnt/data"));
    }
}
