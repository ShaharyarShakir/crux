//! Relocated copies of installed `.pc` files.
//!
//! CMake projects usually generate `.pc` files holding the configure-time
//! install prefix (`prefix=/usr/local`), while Crux installs elsewhere. A
//! package build is therefore given copies whose paths point into the actual
//! installation. The installed files are never modified.

/// Whether `c` can follow a complete path in a `.pc` value.
fn ends_path(c: Option<char>) -> bool {
    c.is_none_or(|c| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | ':' | ','))
}

/// Whether a path can begin after `before`.
fn starts_path(before: &str) -> bool {
    before
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '=' | '"' | '\'' | ':' | ','))
        || ["-I", "-L", "-isystem", "-idirafter"]
            .iter()
            .any(|option| before.ends_with(option))
}

/// pkg-config splits flag values like a shell does.
fn escape(path: &str) -> String {
    path.replace(' ', "\\ ")
}

/// The absolute, literal `prefix` a `.pc` file declares, if any.
fn declared_prefix(content: &str) -> Option<&str> {
    content.lines().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        let value = value.trim();
        (key.trim() == "prefix" && value.starts_with('/') && !value.contains('$')).then_some(value)
    })
}

/// Variable assignments and compiler or linker flag fields carry paths.
fn carries_paths(line: &str) -> bool {
    let line = line.trim_start();
    if line.starts_with('#') {
        return false;
    }
    match line.find([':', '=']) {
        Some(at) if line.as_bytes()[at] == b'=' => true,
        Some(at) => {
            let key = line[..at].trim().to_ascii_lowercase();
            key.starts_with("cflags") || key.starts_with("libs")
        }
        None => false,
    }
}

/// Rewrites every path below `from` that `installed` confirms is part of this
/// installation. Other paths, such as a system library's headers under the same
/// prefix, are kept.
fn replace_paths(line: &str, from: &str, to: &str, installed: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find(from) {
        let after = &rest[at + from.len()..];
        out.push_str(&rest[..at]);
        // The path below the prefix, up to the end of the word or a variable.
        let below: String = after
            .chars()
            .take_while(|c| *c == '/' || *c == '$' || !ends_path(Some(*c)))
            .take_while(|c| *c != '$')
            .collect();
        if starts_path(&out) && ends_path(after.chars().next()) && installed(&below) {
            out.push_str(to);
        } else {
            out.push_str(from);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The relocated text of a `.pc` file found in `pc_dir`, installed under
/// `install_dir`; `None` when its prefix needs no change. `installed` tells
/// whether a path relative to the prefix exists in the installation.
pub(crate) fn relocate(
    content: &str,
    install_dir: &str,
    installed: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let declared = declared_prefix(content)?;
    if declared.starts_with(install_dir) {
        return None;
    }
    let from = declared.trim_end_matches('/');
    let to = escape(install_dir);
    let mut out = String::new();
    for line in content.lines() {
        let is_prefix = line
            .split_once('=')
            .is_some_and(|(key, _)| key.trim() == "prefix");
        if is_prefix {
            out.push_str(&format!("prefix={to}"));
        } else if !from.is_empty() && carries_paths(line) {
            out.push_str(&replace_paths(line, from, &to, installed));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    Some(out)
}

/// `${pcfiledir}` names the directory of the file being read, so a copy placed
/// elsewhere must spell out the original one.
pub(crate) fn pin_pcfiledir(content: &str, pc_dir: &str) -> String {
    content.replace("${pcfiledir}", &escape(pc_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(path: &str) -> bool {
        [
            "",
            "/",
            "/include",
            "/include/base-1",
            "/lib",
            "/lib/libbase.a",
        ]
        .contains(&path)
    }

    #[test]
    fn baked_paths_move_to_the_installation() {
        let pc = "prefix=/usr/local\n\
                  includedir=/usr/local/include\n\
                  libdir=${prefix}/lib\n\
                  # /usr/local/include\n\
                  URL: https://example.invalid/usr/local\n\
                  Cflags: -I/usr/local/include/base-1 -isystem /usr/local/include -DX=1\n\
                  Libs: -L/usr/local/lib /usr/local/lib/libbase.a\n\
                  Libs.private: -L/usr/local/lib -lm\n";
        assert_eq!(
            relocate(pc, "/crux/base", &installed).unwrap(),
            "prefix=/crux/base\n\
             includedir=/crux/base/include\n\
             libdir=${prefix}/lib\n\
             # /usr/local/include\n\
             URL: https://example.invalid/usr/local\n\
             Cflags: -I/crux/base/include/base-1 -isystem /crux/base/include -DX=1\n\
             Libs: -L/crux/base/lib /crux/base/lib/libbase.a\n\
             Libs.private: -L/crux/base/lib -lm\n"
        );
    }

    /// A prefix of `/usr` must not capture references to system packages.
    #[test]
    fn paths_the_installation_does_not_have_are_kept() {
        let pc = "prefix=/usr\n\
                  Cflags: -I/usr/include/freetype2 -I/usr/include -I/usrlocal/include\n";
        assert_eq!(
            relocate(pc, "/crux/x", &installed).unwrap(),
            "prefix=/crux/x\n\
             Cflags: -I/usr/include/freetype2 -I/crux/x/include -I/usrlocal/include\n"
        );
    }

    #[test]
    fn relative_and_already_correct_prefixes_are_left_alone() {
        for pc in [
            "prefix=${pcfiledir}/../..\nCflags: -I${prefix}/include\n",
            "prefix=/crux/base\n",
            "Name: no-prefix\n",
        ] {
            assert_eq!(relocate(pc, "/crux/base", &installed), None, "{pc}");
        }
    }

    #[test]
    fn spaces_are_escaped() {
        assert_eq!(
            relocate("prefix=/usr/local\n", "/my projects/x", &installed).unwrap(),
            "prefix=/my\\ projects/x\n"
        );
        assert_eq!(
            pin_pcfiledir("prefix=${pcfiledir}/../..", "/a b/lib/pkgconfig"),
            "prefix=/a\\ b/lib/pkgconfig/../.."
        );
    }
}
