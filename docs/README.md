# Crux Documentation

This index organizes Crux documentation by audience and purpose. The [repository README](../README.md) is the project overview; the [roadmap](../ROADMAP.md) tracks delivered and planned milestones.

## User-facing documentation

### Guides

Task-oriented instructions for installing Crux, getting started, and using the official package catalog.

- [Installation](guides/installation.md)
- [Quickstart](guides/quickstart.md)
- [Importing Existing C/C++ Projects](guides/import-existing-projects.md)
- [Direct Package Sources](guides/direct-sources.md)
- [Terminal Output, Diagnostics & Verbosity](guides/terminal-output.md)
- [Build Configuration: Compiler Flags, Linker Flags & Sanitizers](guides/build-configuration.md)
- [Compilation Targets](guides/target-configuration.md)
- [Build Sandboxing](guides/build-sandboxing.md)
- [Workspaces](guides/workspaces.md)
- [Official Package Catalog](guides/official-package-catalog.md)
- [Binary Artifact Cache](guides/binary-cache.md)

### Reference

Authoritative descriptions of commands, architecture, and the security model.

- [Architecture](reference/architecture.md)
- [CLI Reference](reference/cli-reference.md)
- [Security Model](reference/security-model.md)

### Contributing

Instructions for maintainers and contributors who change registry data.

- [Contributing to the Official Registry](contributing/official-registry.md)

### Releases

Release process material and published notes.

- [Release Checklist](releases/release-checklist.md)
- [v0.2.4 Release Notes](releases/v0.2.4-release-notes.md)
- [v0.2.3 Release Notes](releases/v0.2.3-release-notes.md)
- [v0.2.2 Release Notes](releases/v0.2.2-release-notes.md)
- [v0.2.1 Release Notes](releases/v0.2.1-release-notes.md)
- [v0.2.0 Release Notes](releases/v0.2.0-release-notes.md)
- [v0.1.0 Release Notes](releases/v0.1.0-release-notes.md)

## Internal engineering reports

These documents record implementation decisions, verification evidence, audits, and historical milestone results. They are not user-facing guides.

- [Architecture Audit](reports/codebase-architecture-audit.md)
- [Dependency Management Report](reports/dependency-management-and-application-integration.md)
- [Project Initialization Report](reports/project-initialization-and-standard-layout.md)
- [Application Build Report](reports/application-build-engine.md)
- [Application Execution Report](reports/crux-run-application-execution.md)
- [Toolchain Configuration Report](reports/project-configuration-and-toolchain-detection.md)
- [Package Ecosystem Expansion Report](reports/package-ecosystem-expansion.md)
- [Registry Resolution and Ad-hoc Run Report](reports/registry-resolution-and-adhoc-run.md)
- [Project Import & Migration Report](reports/existing-project-import-and-migration.md)
- [M24 Direct Sources & Release Report](reports/direct-sources-and-release-readiness.md) — Includes the v0.2.1 hotfix amendment.
- [Release Readiness Audit](reports/v0.1.0-release-readiness-audit.md)
- [v0.1.0 Release Audit](reports/v0.1.0-release-audit.md)
- [v0.1.0 Release Report](reports/v0.1.0-release-report.md)
- [Website Redesign Report](reports/website-redesign-architecture-and-verification.md)
- [M6 Registry Compatibility & Meson Package Definitions](reports/m6-registry-compatibility-and-meson-package-definitions.md)
