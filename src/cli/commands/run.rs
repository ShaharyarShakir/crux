//! Implementation of the `crux run` command.

use crate::build::target::TargetToolchain;
use crate::build::{AppBuildEngine, AppBuildRequest, BuildProfile, prepare_adhoc_build};
use crate::cli::CliError;
use crate::cli::args::RunArgs;
use crate::cli::commands::build::ensure_app_dependencies;
use crate::cli::commands::project_commands::{load_commands, run_custom, run_post_build};
use crate::cli::commands::target::select_target;
use crate::project::config::ProjectConfig;
use crate::project::manifest::{MANIFEST_FILENAME, ProjectLanguage};
use crate::project::workspace::Layout;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Builds and runs the current Crux application project.
pub fn run_run<W: Write, E: Write>(
    project_dir: &Path,
    args: &RunArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    run_run_for(project_dir, args, None, stdout, stderr)
}

/// [`run_run`] for the manifest target `target`, when one is named.
pub(crate) fn run_run_for<W: Write, E: Write>(
    project_dir: &Path,
    args: &RunArgs,
    target: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    if args.is_adhoc() {
        if target.is_some() {
            let err = "--target needs a project; it cannot be used with --bin or --sources";
            writeln!(stderr, "error: {err}")?;
            return Err(CliError::General(err.to_string()));
        }
        return run_adhoc(project_dir, args, stdout, stderr);
    }

    let manifest_path = project_dir.join(MANIFEST_FILENAME);
    if !manifest_path.is_file() {
        let err = format!(
            "manifest not found at '{}': run 'crux init' to initialize a new project",
            manifest_path.display()
        );
        writeln!(stderr, "error: {err}")?;
        return Err(CliError::General(err));
    }

    let config = match ProjectConfig::load_from_dir(project_dir) {
        Ok(config) => config,
        Err(err) => {
            writeln!(stderr, "error: {err}")?;
            return Err(CliError::General(err.to_string()));
        }
    };

    if !config.is_project {
        let err = format!(
            "manifest in '{}' does not define a [project] section; 'crux run' requires a Crux application project",
            project_dir.display()
        );
        writeln!(stderr, "error: {err}")?;
        return Err(CliError::General(err));
    }

    if let Some(ProjectLanguage::Other) = config.language {
        let err = "projects with language 'other' are not supported by 'crux run'; only C and C++ applications can be executed".to_string();
        writeln!(stderr, "error: {err}")?;
        return Err(CliError::General(err));
    }

    let profile = args.profile.unwrap_or(BuildProfile::Debug);

    writeln!(stdout, "Crux Run\n")?;

    let target = select_target(project_dir, target, stderr)?;
    let target_name = target.as_ref().map(|t| t.config.name.as_str());

    // Resolve, lock, and install declared dependencies before compiling.
    ensure_app_dependencies(project_dir, profile, &target, stdout, stderr)?;

    let commands = match &target {
        Some(target) => target.config.commands.clone(),
        None => load_commands(project_dir, stderr)?,
    };

    let engine = AppBuildEngine::new().with_target(target.clone());
    let request = AppBuildRequest::new(project_dir)
        .with_profile(profile)
        .with_force(false)
        .with_verbose(args.verbose);

    let model = match engine.prepare(&request) {
        Ok(model) => model,
        Err(err) => {
            let label = crate::cli::report::project_label(project_dir);
            crate::cli::report::write_build_failure(stderr, &err, &label)?;
            return Err(CliError::Build(Box::new(err)));
        }
    };

    writeln!(stdout, "Project:       {}", model.project_name())?;
    writeln!(
        stdout,
        "Configuration: {}",
        model.profile.as_cmake_build_type()
    )?;
    writeln!(stdout, "Dependencies:  {}", model.dependency_count())?;
    writeln!(stdout, "\nChecking application...")?;
    writeln!(stdout, "Building...")?;

    let app_label = format!("{} v{}", model.project_name(), model.config.version);
    crate::ui::status(stderr, "Compiling", &app_label)?;
    let tee = crate::cli::report::live_output_observer().map(|observer| observer.0);
    let started = std::time::Instant::now();
    let result = match engine.execute_with_tee(&model, false, args.verbose, tee) {
        Ok(result) => result,
        Err(err) => {
            crate::cli::report::write_build_failure(stderr, &err, &app_label)?;
            return Err(CliError::Build(Box::new(err)));
        }
    };
    crate::cli::report::finished(stderr, model.profile, started)?;
    run_post_build(
        &commands,
        &model,
        &result.executable_path,
        target_name,
        stdout,
        stderr,
    )?;
    if let Some(command) = &commands.run {
        writeln!(stdout, "Build successful.\n")?;
        return run_custom(
            command,
            &args.app_args,
            &model,
            &result.executable_path,
            target_name,
            stdout,
            stderr,
        );
    }
    if let Some(target) = target.as_ref().filter(|target| !target.runs_on_host()) {
        let name = &target.config.name;
        let message = format!(
            "'{}' was built for target '{name}', which cannot run on this machine; set \
             [target.{name}.run] command to run it, for example in an emulator",
            result.executable_path.display()
        );
        writeln!(stderr, "error: {message}")?;
        return Err(CliError::General(message));
    }
    crate::ui::status(
        stderr,
        "Running",
        &crate::ui::style().dim(&result.executable_path.display().to_string()),
    )?;

    writeln!(stdout, "Build successful.\n")?;

    let executable_path = &result.executable_path;
    validate_executable_in(executable_path, &model.project_root, target.as_deref()).map_err(
        |msg| {
            writeln!(stderr, "error: {msg}").ok();
            CliError::General(msg)
        },
    )?;

    let run_name = executable_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(model.project_name());
    writeln!(stdout, "Running {run_name}...\n")?;
    stdout.flush()?;
    stderr.flush()?;

    let runtime_directories = model.dependencies.runtime_directories();
    let status = execute_application(
        executable_path,
        &model.project_root,
        &args.app_args,
        &runtime_directories,
    )
    .map_err(|msg| {
        writeln!(stderr, "error: failed to launch application: {msg}").ok();
        CliError::General(format!("failed to launch application: {msg}"))
    })?;

    if status.success() {
        Ok(())
    } else {
        Err(CliError::AppExit(exit_code_from_status(status)))
    }
}

/// Builds and runs explicit C/C++ sources without a `crux.toml` manifest.
fn run_adhoc<W: Write, E: Write>(
    workspace_dir: &Path,
    args: &RunArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    let mut source_paths = Vec::new();
    if let Some(bin) = &args.bin {
        source_paths.push(bin.clone());
    }
    source_paths.extend(args.sources.iter().cloned());

    let profile = args.profile.unwrap_or(BuildProfile::Debug);
    writeln!(stdout, "Crux Run (ad-hoc)\n")?;

    let prepared = prepare_adhoc_build(workspace_dir, &source_paths, &args.include_dirs, profile);
    let (model, plan) = match prepared {
        Ok(prepared) => prepared,
        Err(err) => {
            writeln!(stderr, "error: {err}")?;
            return Err(CliError::Build(Box::new(err)));
        }
    };

    writeln!(stdout, "Target:        {}", plan.target_name)?;
    writeln!(stdout, "Language:      {}", plan.language.display_name())?;
    writeln!(
        stdout,
        "Configuration: {}",
        model.profile.as_cmake_build_type()
    )?;
    writeln!(stdout, "Sources:       {}", model.source_count())?;
    writeln!(stdout, "\nBuilding...")?;

    let engine = AppBuildEngine::new();
    let app_label = format!("{} v{}", model.project_name(), model.config.version);
    crate::ui::status(stderr, "Compiling", &app_label)?;
    let tee = crate::cli::report::live_output_observer().map(|observer| observer.0);
    let started = std::time::Instant::now();
    let result = match engine.execute_with_tee(&model, false, args.verbose, tee) {
        Ok(result) => result,
        Err(err) => {
            crate::cli::report::write_build_failure(stderr, &err, &app_label)?;
            return Err(CliError::Build(Box::new(err)));
        }
    };
    crate::cli::report::finished(stderr, model.profile, started)?;
    crate::ui::status(
        stderr,
        "Running",
        &crate::ui::style().dim(&result.executable_path.display().to_string()),
    )?;

    writeln!(stdout, "Build successful.\n")?;

    validate_executable(&result.executable_path, &model.project_root).map_err(|msg| {
        writeln!(stderr, "error: {msg}").ok();
        CliError::General(msg)
    })?;

    writeln!(stdout, "Running {}...\n", plan.target_name)?;
    stdout.flush()?;
    stderr.flush()?;

    let status = execute_application(&result.executable_path, workspace_dir, &args.app_args, &[])
        .map_err(|msg| {
        writeln!(stderr, "error: failed to launch application: {msg}").ok();
        CliError::General(format!("failed to launch application: {msg}"))
    })?;

    if status.success() {
        Ok(())
    } else {
        Err(CliError::AppExit(exit_code_from_status(status)))
    }
}

pub(crate) fn validate_executable(
    executable_path: &Path,
    project_root: &Path,
) -> Result<(), String> {
    validate_executable_in(executable_path, project_root, None)
}

/// [`validate_executable`] for the build output of `target`.
fn validate_executable_in(
    executable_path: &Path,
    project_root: &Path,
    target: Option<&TargetToolchain>,
) -> Result<(), String> {
    if !executable_path.exists() {
        return Err(format!(
            "executable '{}' was not found after a successful build",
            executable_path.display()
        ));
    }
    if !executable_path.is_file() {
        return Err(format!(
            "executable path '{}' is not a regular file",
            executable_path.display()
        ));
    }

    let canonical_exe = executable_path.canonicalize().map_err(|e| {
        format!(
            "failed to resolve executable path '{}': {e}",
            executable_path.display()
        )
    })?;
    let canonical_root = project_root.canonicalize().map_err(|e| {
        format!(
            "failed to resolve project root '{}': {e}",
            project_root.display()
        )
    })?;
    let expected_build_root = Layout::of(&canonical_root)
        .map_err(|e| e.to_string())?
        .app_state_dir(target.map(|t| t.config.name.as_str()))
        .join("build");
    if !canonical_exe.starts_with(&expected_build_root) {
        return Err(format!(
            "refusing to execute '{}' because it is outside the Crux build output '{}'",
            canonical_exe.display(),
            expected_build_root.display()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(executable_path)
            .map_err(|e| {
                format!(
                    "failed to read executable metadata for '{}': {e}",
                    executable_path.display()
                )
            })?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            return Err(format!(
                "executable '{}' is not marked executable",
                executable_path.display()
            ));
        }
    }

    Ok(())
}

fn execute_application(
    executable_path: &Path,
    working_dir: &Path,
    app_args: &[String],
    runtime_directories: &[PathBuf],
) -> std::io::Result<std::process::ExitStatus> {
    let mut command = Command::new(executable_path);
    command.args(app_args);
    command.current_dir(working_dir);
    command.stdin(Stdio::inherit());
    command.stdout(Stdio::inherit());
    command.stderr(Stdio::inherit());

    add_runtime_directories(&mut command, runtime_directories)?;

    command.status()
}

pub(crate) fn add_runtime_directories(
    command: &mut Command,
    runtime_directories: &[PathBuf],
) -> std::io::Result<()> {
    if !runtime_directories.is_empty() {
        // Make shared dependency libraries resolvable even on platforms or
        // toolchains that do not apply the generated BUILD_RPATH.
        let variable = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else if cfg!(windows) {
            "PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let mut paths = runtime_directories.to_vec();
        if let Some(existing) = std::env::var_os(variable) {
            paths.extend(std::env::split_paths(&existing));
        }
        let joined = std::env::join_paths(paths)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        command.env(variable, joined);
    }
    Ok(())
}

pub(crate) fn exit_code_from_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }

    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDir {
        path: std::path::PathBuf,
    }

    impl TestDir {
        fn new(prefix: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "crux_test_run_{prefix}_{nanos}_{}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("failed to create temporary test directory");
            Self { path }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn test_validate_executable_nonexistent() {
        let temp = TestDir::new("nonexistent");
        let root = temp.path.canonicalize().unwrap();
        let exe = root.join(".crux/build/debug/missing_binary");
        let res = validate_executable(&exe, &root);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("was not found"));
    }

    #[test]
    fn test_validate_executable_directory_not_file() {
        let temp = TestDir::new("dir_not_file");
        let root = temp.path.canonicalize().unwrap();
        let build_dir = root.join(".crux").join("build");
        fs::create_dir_all(&build_dir).unwrap();
        let fake_exe = build_dir.join("not_a_file");
        fs::create_dir_all(&fake_exe).unwrap();

        let res = validate_executable(&fake_exe, &root);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("is not a regular file"));
    }

    #[test]
    fn test_validate_executable_outside_build_root() {
        let temp = TestDir::new("outside_build");
        let root = temp.path.canonicalize().unwrap();
        let outside_exe = root.join("external_bin");
        fs::write(&outside_exe, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&outside_exe, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let res = validate_executable(&outside_exe, &root);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("outside the Crux build output"));
    }

    #[test]
    fn test_validate_executable_valid() {
        let temp = TestDir::new("valid");
        let root = temp.path.canonicalize().unwrap();
        let build_dir = root.join(".crux").join("build").join("debug");
        fs::create_dir_all(&build_dir).unwrap();
        let exe = build_dir.join("app");
        fs::write(&exe, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let res = validate_executable(&exe, &root);
        assert!(res.is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn test_validate_executable_non_executable_permissions() {
        let temp = TestDir::new("non_exec_perms");
        let root = temp.path.canonicalize().unwrap();
        let build_dir = root.join(".crux").join("build").join("debug");
        fs::create_dir_all(&build_dir).unwrap();
        let exe = build_dir.join("app_no_exec");
        fs::write(&exe, "plain text").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let res = validate_executable(&exe, &root);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("is not marked executable"));
    }
}
