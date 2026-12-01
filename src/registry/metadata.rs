//! Package registry metadata, manifests, and definition models.

use crate::dependency::Dependency;
use crate::lock::Checksum;
use crate::package::PackageMetadata;
use crate::resolution::{GitRef, PackageSource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Standard file name for registry manifest.
pub const REGISTRY_MANIFEST_FILENAME: &str = "registry.toml";

/// Standard file name for package definitions.
pub const PACKAGE_DEFINITION_FILENAME: &str = "package.toml";

/// Supported registry format version.
pub const CURRENT_REGISTRY_FORMAT_VERSION: u32 = 1;

/// Current package-definition schema version.
///
/// This is the single registry compatibility mechanism. Definitions that omit
/// the field use the current schema; definitions with a newer version are
/// isolated by `GitRegistry` instead of failing the whole registry.
pub const CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION: u32 = 2;

fn current_package_definition_schema_version() -> u32 {
    CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION
}

/// Reads the declared schema version without validating the rest of the
/// definition. Used by registry loading to isolate definitions from newer
/// clients before strict parsing encounters unknown keys.
pub(crate) fn declared_package_definition_schema_version(text: &str) -> Option<u32> {
    let value: toml::Value = toml::from_str(text).ok()?;
    let version = value.get("package")?.get("schema_version")?.as_integer()?;
    u32::try_from(version).ok()
}

/// Registry manifest located at `registry.toml` in the registry root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryManifest {
    pub format_version: u32,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// Represents the `[source]` section of a `package.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSection {
    #[serde(rename = "type")]
    pub source_type: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default, rename = "rev")]
    pub rev: Option<String>,
}

/// Represents the `[build]` section of a `package.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSection {
    pub system: String,
    /// Deterministic CMake options applied when building this package.
    #[serde(default)]
    pub cmake_args: Vec<String>,
    /// Meson options applied in declared order when building this package.
    #[serde(default)]
    pub meson_args: Vec<String>,
}

/// Raw deserialization model for `package.toml`.
///
/// The `[source]` section is required in registry definitions but optional for
/// direct sources, where the dependency declaration is the authoritative source
/// identity. Dependencies accept either SemVer strings or source inline tables.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPackageDefinition {
    pub package: RawPackageMetadataSection,
    #[serde(default)]
    pub source: Option<SourceSection>,
    #[serde(default)]
    pub build: Option<BuildSection>,
    #[serde(default)]
    pub dependencies: Option<BTreeMap<String, toml::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPackageMetadataSection {
    pub name: String,
    pub version: String,
    #[serde(default = "current_package_definition_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
}

/// A validated package definition loaded from a registry or direct source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDefinition {
    pub metadata: PackageMetadata,
    pub source: PackageSourceDefinition,
    pub build: Option<BuildSection>,
    pub dependencies: Vec<Dependency>,
}

/// Validated source definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageSourceDefinition {
    Archive {
        url: String,
        checksum: Checksum,
    },
    Git {
        url: String,
        requested: GitRef,
        resolved_commit: Option<String>,
    },
    Path {
        path: String,
    },
}

impl PackageSourceDefinition {
    /// Converts a canonical locked source identity into a source definition.
    pub fn from_package_source(source: &PackageSource) -> Result<Self, String> {
        let direct = source
            .direct()
            .ok_or_else(|| format!("source '{source}' is not a direct source"))?;
        Ok(match direct {
            crate::resolution::DirectSource::Git {
                url,
                requested,
                resolved_commit,
            } => Self::Git {
                url,
                requested,
                resolved_commit,
            },
            crate::resolution::DirectSource::Archive { url, checksum } => {
                Self::Archive { url, checksum }
            }
            crate::resolution::DirectSource::Path { path } => Self::Path { path },
        })
    }
}

/// Meson options owned by Crux. Package authors cannot override them: they
/// decide the build profile, the install layout, the library type, wrap
/// downloads, relocatability and where dependencies are found.
const CRUX_MANAGED_MESON_OPTIONS: &[&str] = &[
    "backend",
    "buildtype",
    "debug",
    "optimization",
    "prefix",
    "libdir",
    "bindir",
    "datadir",
    "includedir",
    "mandir",
    "sysconfdir",
    "localstatedir",
    "sharedstatedir",
    "default_library",
    "wrap_mode",
    "pkgconfig.relocatable",
    "pkg_config_path",
    "cmake_prefix_path",
];

fn invalid_cli_argument(arg: &str) -> bool {
    arg.is_empty()
        || !arg.starts_with('-')
        || arg.chars().any(|c| c == '\0' || c == '\n' || c == '\r')
}

/// Validates one argv-only Meson option, returning a diagnosis on failure.
///
/// Only the `-Dname=value` form is accepted. Meson also takes long options and
/// any unambiguous abbreviation of them (`--default-lib`), so a list of
/// forbidden spellings cannot be complete.
pub(crate) fn validate_meson_arg(arg: &str) -> Result<(), String> {
    let invalid = || {
        format!(
            "invalid Meson argument '{arg}': expected one option of the form '-Dname=value' \
             (for example '-Dauto_features=disabled' instead of '--auto-features=disabled')"
        )
    };
    if invalid_cli_argument(arg) {
        return Err(invalid());
    }
    let (name, _) = arg
        .strip_prefix("-D")
        .and_then(|option| option.split_once('='))
        .ok_or_else(invalid)?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-+.:".contains(c))
    {
        return Err(invalid());
    }
    // `subproject:name` and `build.name` set the same option in another scope.
    let unscoped = name.rsplit(':').next().unwrap_or(name);
    let unscoped = unscoped.strip_prefix("build.").unwrap_or(unscoped);
    if CRUX_MANAGED_MESON_OPTIONS.contains(&unscoped) {
        return Err(format!(
            "Meson option '{name}' is managed by Crux and cannot be set in 'meson_args' \
             (rejected argument '{arg}')"
        ));
    }
    Ok(())
}

/// Validates and converts a `package.toml` document into a package definition.
///
/// `source_override` is used for direct sources, where the source identity comes
/// from the dependency declaration rather than the package metadata.
pub fn parse_package_definition(
    text: &str,
    origin: &std::path::Path,
    source_override: Option<PackageSourceDefinition>,
) -> Result<PackageDefinition, crate::registry::RegistryError> {
    use crate::registry::RegistryError;

    let raw: RawPackageDefinition = toml::from_str(text)
        .map_err(|e| RegistryError::Toml(format!("failed to parse '{}': {e}", origin.display())))?;

    if raw.package.schema_version == 0 {
        return Err(RegistryError::Validation(format!(
            "package definition '{}' declares schema version 0; expected 1 or newer",
            origin.display()
        )));
    }
    if raw.package.schema_version > CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION {
        return Err(RegistryError::Validation(format!(
            "package definition '{}' uses schema version {}, but this Crux build supports up to {}; upgrade Crux or select an older package version",
            origin.display(),
            raw.package.schema_version,
            CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION
        )));
    }

    let name = crate::package::PackageName::new(&raw.package.name).map_err(|e| {
        RegistryError::InvalidPackageName(format!(
            "invalid package name '{}' in '{}': {e}",
            raw.package.name,
            origin.display()
        ))
    })?;
    let version = semver::Version::parse(&raw.package.version).map_err(|e| {
        RegistryError::InvalidVersion(format!(
            "invalid version '{}' in '{}': {e}",
            raw.package.version,
            origin.display()
        ))
    })?;

    let metadata = PackageMetadata {
        name: name.clone(),
        version: version.clone(),
        description: raw.package.description,
        license: raw.package.license,
        homepage: raw.package.homepage,
        repository: raw.package.repository,
    };

    let source = match source_override {
        Some(source) => source,
        None => {
            let section = raw.source.ok_or_else(|| {
                RegistryError::Validation(format!(
                    "package definition '{}' is missing a [source] section",
                    origin.display()
                ))
            })?;
            match section.source_type.as_str() {
                "archive" => {
                    let checksum_str = section.checksum.ok_or_else(|| {
                        RegistryError::Validation(format!(
                            "package '{} {version}' has source type 'archive' but lacks a required checksum",
                            name
                        ))
                    })?;
                    let checksum = Checksum::parse(&checksum_str).map_err(|e| {
                        RegistryError::Validation(format!(
                            "invalid checksum in '{} {version}': {e}",
                            name
                        ))
                    })?;
                    PackageSourceDefinition::Archive {
                        url: section.url,
                        checksum,
                    }
                }
                "git" => {
                    let requested = match section.rev {
                        Some(rev) => GitRef::Rev(rev),
                        None => GitRef::Head,
                    };
                    if let Err(err) = requested.validate() {
                        return Err(RegistryError::Validation(format!(
                            "invalid Git revision in '{} {version}': {err}",
                            name
                        )));
                    }
                    PackageSourceDefinition::Git {
                        url: section.url,
                        requested,
                        resolved_commit: None,
                    }
                }
                other => {
                    return Err(RegistryError::Validation(format!(
                        "unsupported source type '{other}' in '{} {version}'",
                        name
                    )));
                }
            }
        }
    };

    let mut dependencies = Vec::new();
    if let Some(deps_map) = raw.dependencies {
        for (dep_name, value) in deps_map {
            let dep = crate::manifest::parse_dependency_value(&dep_name, value).map_err(|e| {
                RegistryError::Validation(format!(
                    "invalid dependency '{dep_name}' in '{} {version}': {e}",
                    name
                ))
            })?;
            dependencies.push(dep);
        }
        dependencies.sort();
    }

    let build = match raw.build {
        Some(mut build) => {
            for arg in &build.cmake_args {
                if invalid_cli_argument(arg) {
                    return Err(RegistryError::Validation(format!(
                        "invalid CMake argument '{arg}' in '{} {version}'",
                        name
                    )));
                }
            }
            if build.system == "meson" {
                if !build.cmake_args.is_empty() {
                    return Err(RegistryError::Validation(format!(
                        "'cmake_args' cannot be used with the Meson build system in '{} {version}'; use 'meson_args'",
                        name
                    )));
                }
                if raw.package.schema_version < 2 && !build.meson_args.is_empty() {
                    return Err(RegistryError::Validation(format!(
                        "'meson_args' requires package schema version 2 in '{} {version}'",
                        name
                    )));
                }
                for arg in &build.meson_args {
                    if let Err(reason) = validate_meson_arg(arg) {
                        return Err(RegistryError::Validation(format!(
                            "{reason} in '{} {version}'",
                            name
                        )));
                    }
                }
            } else if !build.meson_args.is_empty() {
                return Err(RegistryError::Validation(format!(
                    "'meson_args' requires build system 'meson' in '{} {version}'",
                    name
                )));
            }
            build.cmake_args.sort();
            Some(build)
        }
        None => None,
    };

    Ok(PackageDefinition {
        metadata,
        source,
        build,
        dependencies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn definition_with_rev(rev: &str) -> String {
        format!(
            r#"
[package]
name = "demo"
version = "1.0.0"

[source]
type = "git"
url = "https://example.invalid/demo.git"
rev = "{rev}"
"#
        )
    }

    #[test]
    fn rejects_unsafe_registry_git_revision() {
        let text = definition_with_rev("../unsafe");
        let err = parse_package_definition(text.as_str(), Path::new("package.toml"), None)
            .expect_err("unsafe Git revision must be rejected");
        assert!(matches!(err, crate::registry::RegistryError::Validation(_)));
    }

    #[test]
    fn accepts_valid_registry_git_revision() {
        let text = definition_with_rev("v1.2.3");
        let definition = parse_package_definition(text.as_str(), Path::new("package.toml"), None)
            .expect("valid Git revision should be accepted");
        assert_eq!(
            definition.source,
            PackageSourceDefinition::Git {
                url: "https://example.invalid/demo.git".to_string(),
                requested: GitRef::Rev("v1.2.3".to_string()),
                resolved_commit: None,
            }
        );
    }

    fn meson_definition(schema_version: u32, args: &str) -> String {
        format!(
            r#"
[package]
name = "demo"
version = "1.0.0"
schema_version = {schema_version}

[source]
type = "git"
url = "https://example.invalid/demo.git"

[build]
system = "meson"
meson_args = [{args}]
"#
        )
    }

    #[test]
    fn meson_args_keep_declared_order() {
        let text = meson_definition(2, "\"-Dsecond=2\", \"-Dfirst=1\"");
        let definition = parse_package_definition(text.as_str(), Path::new("package.toml"), None)
            .expect("schema version 2 should be supported");
        assert_eq!(
            definition.build.unwrap().meson_args,
            vec!["-Dsecond=2", "-Dfirst=1"]
        );
    }

    #[test]
    fn rejects_unsupported_schema_version() {
        let text = meson_definition(CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION + 1, "");
        let err = parse_package_definition(text.as_str(), Path::new("package.toml"), None)
            .expect_err("future schema version must be rejected");
        assert!(err.to_string().contains("upgrade Crux"));
    }

    #[test]
    fn rejects_managed_meson_args_in_definitions() {
        let text = meson_definition(2, "\"-Dprefix=/opt/demo\"");
        let err = parse_package_definition(text.as_str(), Path::new("package.toml"), None)
            .expect_err("Crux-managed Meson options must be rejected");
        assert!(err.to_string().contains("'prefix' is managed by Crux"));
    }

    #[test]
    fn meson_args_require_schema_version_2() {
        let text = meson_definition(1, "\"-Ddemo=on\"");
        let err = parse_package_definition(text.as_str(), Path::new("package.toml"), None)
            .expect_err("schema version 1 must not silently accept meson_args");
        assert!(err.to_string().contains("schema version 2"));
    }

    #[test]
    fn meson_args_cannot_reach_managed_options_by_another_spelling() {
        for arg in [
            // Abbreviated and long spellings Meson also accepts.
            "--default-lib=shared",
            "--wrap-m=default",
            "--prefix",
            "--cross-file=cross.ini",
            "--native-file=native.ini",
            "--pkg-config-path=/usr/lib/pkgconfig",
            "--auto-features=disabled",
            "--reconfigure",
            "-Dincludedir=elsewhere",
            "-Dlibdir=lib64",
            "-Dprefix=/opt",
            "-Ddefault_library=shared",
            "-Dsub:default_library=shared",
            "-Dwrap_mode=default",
            "-Dbackend=none",
            "-Dbuildtype=plain",
            "-Ddebug=false",
            "-Doptimization=0",
            "-Dpkgconfig.relocatable=false",
            "-Dpkg_config_path=/usr/lib/pkgconfig",
            "-Dbuild.pkg_config_path=/usr/lib/pkgconfig",
            "-Dcmake_prefix_path=/usr",
            // Not a `-Dname=value` option.
            "-D",
            "-Dflag",
            "-D=value",
            "-D prefix=/opt",
            "-Dprefix =/opt",
        ] {
            assert!(validate_meson_arg(arg).is_err(), "accepted {arg:?}");
        }
        for arg in [
            "-Dtests=false",
            "-Dauto_features=disabled",
            "-Dsub:docs=false",
            "-Dc_args=-DNAME=value with space",
            "-Dempty=",
        ] {
            assert_eq!(validate_meson_arg(arg), Ok(()), "{arg:?}");
        }
    }
}
