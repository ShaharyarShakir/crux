//! CMake consumer script generation and atomic file emission.

use super::IntegrationError;
use super::validation::ValidatedPackageInstallation;
use crate::build::BuildProfile;
use crate::core::paths::normalize_path;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Default relative output path for the CMake integration script.
pub const DEFAULT_CMAKE_INTEGRATION_SUBPATH: &str = ".crux/cmake/CruxDependencies.cmake";

/// Result of generating the CMake integration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationResult {
    pub integrated_packages: Vec<ValidatedPackageInstallation>,
    pub output_path: PathBuf,
    pub content: String,
}

/// Escapes a path string for safe inclusion in CMake scripts.
pub fn escape_cmake_path(path: &str) -> Result<String, IntegrationError> {
    if path.contains('\n') || path.contains('\r') || path.contains('\0') {
        return Err(IntegrationError::InvalidPath(format!(
            "path contains forbidden newline or null characters: '{path}'"
        )));
    }

    // Canonicalize Windows backslashes to forward slashes for CMake
    let normalized = path.replace('\\', "/");
    let mut escaped = String::with_capacity(normalized.len() + 10);
    for ch in normalized.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '$' => escaped.push_str("\\$"),
            ';' => escaped.push_str("\\;"),
            c => escaped.push(c),
        }
    }
    Ok(escaped)
}

/// Sanitizes a package name for use as a valid CMake variable identifier.
pub fn sanitize_cmake_identifier(name: &str) -> String {
    let mut ident = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            ident.push(ch.to_ascii_uppercase());
        } else {
            ident.push('_');
        }
    }
    if ident.is_empty() {
        "CRUX_PKG".to_string()
    } else {
        ident
    }
}

/// The relative path from the directory of `output` to `project_root`.
fn path_to_root(output: &Path, project_root: &Path) -> Result<String, IntegrationError> {
    let absolute = |path: &Path| {
        std::path::absolute(path)
            .map(|path| normalize_path(&path))
            .map_err(|err| {
                IntegrationError::InvalidPath(format!("cannot resolve '{}': {err}", path.display()))
            })
    };
    let (output, root) = (absolute(output)?, absolute(project_root)?);
    let from: Vec<_> = output.parent().unwrap_or(&output).components().collect();
    let to: Vec<_> = root.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let relative: PathBuf = std::iter::repeat_n(Component::ParentDir, from.len() - shared)
        .chain(to[shared..].iter().copied())
        .collect();
    match relative.to_str() {
        Some("") => Ok(".".to_string()),
        Some(path) => Ok(path.to_string()),
        None => Err(IntegrationError::InvalidPath(format!(
            "'{}' is not valid UTF-8",
            relative.display()
        ))),
    }
}

/// Generates the complete, deterministic contents of `CruxDependencies.cmake`.
pub fn generate_cmake_dependencies(
    _project_root: &Path,
    packages: &[ValidatedPackageInstallation],
) -> Result<String, IntegrationError> {
    generate_for_state_dir(packages, ".crux", "../..")
}

/// [`generate_cmake_dependencies`] for the state directory `state`, relative to
/// the project root, in a file from whose directory `to_root` leads back there.
fn generate_for_state_dir(
    packages: &[ValidatedPackageInstallation],
    state: &str,
    to_root: &str,
) -> Result<String, IntegrationError> {
    let to_root = escape_cmake_path(to_root)?;
    let mut out = String::new();

    out.push_str(
        "# =============================================================================\n",
    );
    out.push_str("# Generated automatically by Crux. DO NOT EDIT MANUALLY.\n");
    out.push_str("# Subsystem: Crux CMake Consumer Integration\n");
    out.push_str(&format!("# Target: {state}/cmake/CruxDependencies.cmake\n"));
    out.push_str(
        "# =============================================================================\n\n",
    );

    out.push_str("cmake_minimum_required(VERSION 3.20)\n\n");

    out.push_str("# Guard against duplicate inclusions\n");
    out.push_str("if(DEFINED _CRUX_DEPENDENCIES_INCLUDED)\n");
    out.push_str("    return()\n");
    out.push_str("endif()\n");
    out.push_str("set(_CRUX_DEPENDENCIES_INCLUDED TRUE)\n\n");

    out.push_str("# Determine the Crux project root directory relative to this file\n");
    out.push_str(&format!(
        "get_filename_component(_CRUX_PROJECT_DIR \"${{CMAKE_CURRENT_LIST_DIR}}/{to_root}\" ABSOLUTE)\n\n"
    ));

    if packages.is_empty() {
        out.push_str("# Note: No Crux dependencies are currently configured or installed.\n");
        return Ok(out);
    }

    let mut sorted_packages = packages.to_vec();
    sorted_packages.sort_by(|a, b| a.package_id.name().cmp(b.package_id.name()));

    let mut prefix_vars = Vec::new();

    for pkg in &sorted_packages {
        let pkg_name = pkg.package_id.name().as_str();
        let pkg_version = pkg.package_id.version().to_string();
        let safe_ident = sanitize_cmake_identifier(pkg_name);
        let prefix_var = format!("_CRUX_{safe_ident}_PREFIX");

        let rel_path = format!(
            "{state}/installed/{}/{}/{}",
            pkg_name,
            pkg_version,
            pkg.fingerprint.hex_digest()
        );
        let escaped_rel_path = escape_cmake_path(&rel_path)?;

        out.push_str(&format!("# Dependency: {pkg_name} ({pkg_version})\n"));
        out.push_str(&format!(
            "set({prefix_var} \"${{_CRUX_PROJECT_DIR}}/{escaped_rel_path}\")\n"
        ));
        out.push_str(&format!("if(NOT IS_DIRECTORY \"${{{prefix_var}}}\")\n"));
        out.push_str(&format!(
            "    message(FATAL_ERROR \"Crux dependency '{pkg_name}' ({pkg_version}) not found at expected path: '${{{prefix_var}}}'. Run 'crux install' to restore installed dependencies.\")\n"
        ));
        out.push_str("endif()\n\n");

        prefix_vars.push(prefix_var.clone());

        out.push_str(&format!(
            "if(IS_DIRECTORY \"${{{prefix_var}}}/share/cmake/Modules\")\n"
        ));
        out.push_str(&format!(
            "    list(APPEND _CRUX_ORDERED_MODULE_PATHS \"${{{prefix_var}}}/share/cmake/Modules\")\n"
        ));
        out.push_str("endif()\n");
        out.push_str(&format!("if(IS_DIRECTORY \"${{{prefix_var}}}/cmake\")\n"));
        out.push_str(&format!(
            "    list(APPEND _CRUX_ORDERED_MODULE_PATHS \"${{{prefix_var}}}/cmake\")\n"
        ));
        out.push_str("endif()\n");
        out.push_str(&format!(
            "if(IS_DIRECTORY \"${{{prefix_var}}}/lib/pkgconfig\")\n"
        ));
        out.push_str(&format!(
            "    list(APPEND _CRUX_ORDERED_PKG_CONFIG_PATHS \"${{{prefix_var}}}/lib/pkgconfig\")\n"
        ));
        out.push_str("endif()\n");
        out.push_str(&format!(
            "if(IS_DIRECTORY \"${{{prefix_var}}}/share/pkgconfig\")\n"
        ));
        out.push_str(&format!(
            "    list(APPEND _CRUX_ORDERED_PKG_CONFIG_PATHS \"${{{prefix_var}}}/share/pkgconfig\")\n"
        ));
        out.push_str("endif()\n\n");
    }

    out.push_str("# Prepend Crux package prefixes so that Crux dependencies take priority\n");
    out.push_str("# over system and environment search paths while preserving existing entries.\n");
    out.push_str("set(_CRUX_ORDERED_PREFIXES\n");
    for var in &prefix_vars {
        out.push_str(&format!("    \"${{{var}}}\"\n"));
    }
    out.push_str(")\n\n");

    out.push_str("set(_CRUX_FINAL_PREFIX_PATH \"\")\n");
    out.push_str("foreach(_crux_p IN LISTS _CRUX_ORDERED_PREFIXES)\n");
    out.push_str("    if(NOT \"${_crux_p}\" IN_LIST _CRUX_FINAL_PREFIX_PATH)\n");
    out.push_str("        list(APPEND _CRUX_FINAL_PREFIX_PATH \"${_crux_p}\")\n");
    out.push_str("    endif()\n");
    out.push_str("endforeach()\n");
    out.push_str("foreach(_crux_p IN LISTS CMAKE_PREFIX_PATH)\n");
    out.push_str("    if(NOT \"${_crux_p}\" IN_LIST _CRUX_FINAL_PREFIX_PATH)\n");
    out.push_str("        list(APPEND _CRUX_FINAL_PREFIX_PATH \"${_crux_p}\")\n");
    out.push_str("    endif()\n");
    out.push_str("endforeach()\n");
    out.push_str("set(CMAKE_PREFIX_PATH \"${_CRUX_FINAL_PREFIX_PATH}\")\n\n");

    out.push_str("# Update CMAKE_MODULE_PATH if any dependency provides CMake modules\n");
    out.push_str("if(DEFINED _CRUX_ORDERED_MODULE_PATHS)\n");
    out.push_str("    set(_CRUX_FINAL_MODULE_PATH \"\")\n");
    out.push_str("    foreach(_crux_m IN LISTS _CRUX_ORDERED_MODULE_PATHS)\n");
    out.push_str("        if(NOT \"${_crux_m}\" IN_LIST _CRUX_FINAL_MODULE_PATH)\n");
    out.push_str("            list(APPEND _CRUX_FINAL_MODULE_PATH \"${_crux_m}\")\n");
    out.push_str("        endif()\n");
    out.push_str("    endforeach()\n");
    out.push_str("    foreach(_crux_m IN LISTS CMAKE_MODULE_PATH)\n");
    out.push_str("        if(NOT \"${_crux_m}\" IN_LIST _CRUX_FINAL_MODULE_PATH)\n");
    out.push_str("            list(APPEND _CRUX_FINAL_MODULE_PATH \"${_crux_m}\")\n");
    out.push_str("        endif()\n");
    out.push_str("    endforeach()\n");
    out.push_str("    set(CMAKE_MODULE_PATH \"${_CRUX_FINAL_MODULE_PATH}\")\n");
    out.push_str("endif()\n\n");

    out.push_str("# Update PKG_CONFIG_PATH if any dependency provides pkg-config metadata\n");
    out.push_str("if(DEFINED _CRUX_ORDERED_PKG_CONFIG_PATHS)\n");
    out.push_str("    set(_CRUX_FINAL_PKG_CONFIG_PATH \"\")\n");
    out.push_str("    foreach(_crux_pc IN LISTS _CRUX_ORDERED_PKG_CONFIG_PATHS)\n");
    out.push_str("        if(NOT \"${_crux_pc}\" IN_LIST _CRUX_FINAL_PKG_CONFIG_PATH)\n");
    out.push_str("            list(APPEND _CRUX_FINAL_PKG_CONFIG_PATH \"${_crux_pc}\")\n");
    out.push_str("        endif()\n");
    out.push_str("    endforeach()\n");
    out.push_str("    if(WIN32)\n");
    out.push_str("        string(REPLACE \";\" \";\" _CRUX_PKG_CONFIG_JOINED \"${_CRUX_FINAL_PKG_CONFIG_PATH}\")\n");
    out.push_str("        if(DEFINED ENV{PKG_CONFIG_PATH} AND NOT \"$ENV{PKG_CONFIG_PATH}\" STREQUAL \"\")\n");
    out.push_str("            set(ENV{PKG_CONFIG_PATH} \"${_CRUX_PKG_CONFIG_JOINED};$ENV{PKG_CONFIG_PATH}\")\n");
    out.push_str("        else()\n");
    out.push_str("            set(ENV{PKG_CONFIG_PATH} \"${_CRUX_PKG_CONFIG_JOINED}\")\n");
    out.push_str("        endif()\n");
    out.push_str("    else()\n");
    out.push_str("        string(REPLACE \";\" \":\" _CRUX_PKG_CONFIG_JOINED \"${_CRUX_FINAL_PKG_CONFIG_PATH}\")\n");
    out.push_str("        if(DEFINED ENV{PKG_CONFIG_PATH} AND NOT \"$ENV{PKG_CONFIG_PATH}\" STREQUAL \"\")\n");
    out.push_str("            set(ENV{PKG_CONFIG_PATH} \"${_CRUX_PKG_CONFIG_JOINED}:$ENV{PKG_CONFIG_PATH}\")\n");
    out.push_str("        else()\n");
    out.push_str("            set(ENV{PKG_CONFIG_PATH} \"${_CRUX_PKG_CONFIG_JOINED}\")\n");
    out.push_str("        endif()\n");
    out.push_str("    endif()\n");
    out.push_str("endif()\n");

    Ok(out)
}

/// Atomically writes the generated CMake integration script to disk.
pub fn write_cmake_dependencies_atomically(
    output_path: &Path,
    content: &str,
) -> Result<(), IntegrationError> {
    let parent = output_path.parent().ok_or_else(|| {
        IntegrationError::InvalidPath(format!(
            "output path '{}' has no parent directory",
            output_path.display()
        ))
    })?;

    fs::create_dir_all(parent).map_err(IntegrationError::Io)?;

    crate::core::filesystem::write_atomically(output_path, content.as_bytes())
        .map_err(IntegrationError::Io)?;
    Ok(())
}

/// High-level generator managing CMake consumer integration for Crux projects.
#[derive(Debug, Clone)]
pub struct CMakeIntegrationGenerator {
    project_root: PathBuf,
    profile: BuildProfile,
    output_path: PathBuf,
    /// The state directory holding the installations, relative to the root.
    state: String,
}

impl CMakeIntegrationGenerator {
    /// Creates a new generator for the given project root directory.
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        let root = project_root.into();
        let output_path = root
            .join(".crux")
            .join("cmake")
            .join("CruxDependencies.cmake");
        Self {
            project_root: root,
            profile: BuildProfile::Release,
            output_path,
            state: ".crux".to_string(),
        }
    }

    /// Integrates the installations of a target, by default into its own
    /// directory.
    pub(crate) fn with_target(mut self, name: &str) -> Self {
        self.state = format!(".crux/targets/{name}");
        self.output_path = self
            .project_root
            .join(&self.state)
            .join("cmake")
            .join("CruxDependencies.cmake");
        self
    }

    /// Reads installations from `state`, relative to the root.
    pub(crate) fn with_state(mut self, state: String) -> Self {
        self.state = state;
        self
    }

    /// Sets the target build profile.
    pub fn with_profile(mut self, profile: BuildProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Sets a custom output path for the generated CMake file.
    pub fn with_output_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.output_path = path.into();
        self
    }

    /// Returns the project root directory.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Returns the target output path.
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Returns the build profile.
    pub fn profile(&self) -> BuildProfile {
        self.profile
    }

    /// Generates and atomically writes the CMake integration file for the given validated packages.
    pub fn integrate_packages(
        &self,
        packages: &[ValidatedPackageInstallation],
    ) -> Result<IntegrationResult, IntegrationError> {
        let to_root = path_to_root(&self.output_path, &self.project_root)?;
        let content = generate_for_state_dir(packages, &self.state, &to_root)?;
        write_cmake_dependencies_atomically(&self.output_path, &content)?;
        Ok(IntegrationResult {
            integrated_packages: packages.to_vec(),
            output_path: self.output_path.clone(),
            content,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_project_root_is_found_from_wherever_the_file_is_written() {
        let root = std::env::temp_dir().join(format!("crux_integrate_root_{}", std::process::id()));
        let content = |output: &str, target: Option<&str>| {
            let mut generator = CMakeIntegrationGenerator::new(&root);
            if let Some(name) = target {
                generator = generator.with_target(name);
            }
            if !output.is_empty() {
                generator = generator.with_output_path(root.join(output));
            }
            generator.integrate_packages(&[]).unwrap().content
        };
        for (output, target, to_root) in [
            ("", None, "../.."),
            ("", Some("board"), "../../../.."),
            (".crux/cmake/Board.cmake", Some("board"), "../.."),
            ("Dependencies.cmake", None, "."),
            ("a/b/c/Dependencies.cmake", None, "../../.."),
            ("a/../b/Dependencies.cmake", None, ".."),
        ] {
            let expected = format!("\"${{CMAKE_CURRENT_LIST_DIR}}/{to_root}\"");
            let content = content(output, target);
            assert!(
                content.contains(&expected),
                "{output} {target:?}\n{content}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}
