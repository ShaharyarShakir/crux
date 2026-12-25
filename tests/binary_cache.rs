//! Signed binary artifact cache, end to end.
//!
//! The real `crux` binary builds registry packages whose sources are local Git
//! repositories, publishes them to a directory cache and installs them into
//! other projects. Nothing is fetched from a network.

#![cfg(target_os = "linux")]

use crux::binary_cache::keys::PrivateKey;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(1);

struct World {
    root: PathBuf,
    public_key: String,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[track_caller]
fn assert_has(output: &str, needle: &str) {
    assert!(output.contains(needle), "missing {needle:?} in:\n{output}");
}

#[track_caller]
fn assert_lacks(output: &str, needle: &str) {
    assert!(
        !output.contains(needle),
        "unexpected {needle:?} in:\n{output}"
    );
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl World {
    /// Registry `mid -> leaf` (`mid_value()` is `leaf_value() + 1`), a signing
    /// key, and a producer home that records builds.
    fn new(name: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("crux_binary_{name}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("cache")).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let mut world = Self {
            root,
            public_key: String::new(),
        };
        write(
            &world.root.join("registry/registry.toml"),
            "format_version = 1\nname = \"default\"\ndescription = \"test\"\n",
        );
        world.package(
            "leaf",
            &[],
            &[
                ("include/leaf.h", "int leaf_value(void);\n"),
                ("lib.c", "int leaf_value(void) { return 10; }\n"),
            ],
            "",
        );
        world.package(
            "mid",
            &["leaf"],
            &[
                ("include/mid.h", "int mid_value(void);\n"),
                (
                    "lib.c",
                    "#include <leaf.h>\nint mid_value(void) { return leaf_value() + 1; }\n",
                ),
            ],
            "find_path(LEAF leaf.h REQUIRED)\ntarget_include_directories(mid PRIVATE ${LEAF})\n",
        );
        world.git(&world.root.join("registry"), &["init", "-q"]);

        world.ok(
            &world.root,
            "producer-home",
            &["cache", "keygen", "signing.key"],
        );
        world.public_key = fs::read_to_string(world.root.join("signing.key.pub"))
            .unwrap()
            .trim()
            .to_string();
        write(
            &world.root.join("producer-home/binary-cache.toml"),
            "record_builds = true\n",
        );
        world
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn package(
        &self,
        name: &str,
        dependencies: &[&str],
        files: &[(&str, &str)],
        extra_cmake: &str,
    ) {
        let repo = self.root.join("src").join(name);
        for (path, content) in files {
            write(&repo.join(path), content);
        }
        write(
            &repo.join("CMakeLists.txt"),
            &format!(
                "cmake_minimum_required(VERSION 3.16)\nproject({name} LANGUAGES C)\n\
                 add_library({name} STATIC lib.c)\ntarget_include_directories({name} PRIVATE include)\n\
                 {extra_cmake}install(TARGETS {name} ARCHIVE DESTINATION lib)\n\
                 install(DIRECTORY include/ DESTINATION include)\n"
            ),
        );
        self.git(&repo, &["init", "-q", "-b", "main"]);
        self.git(&repo, &["add", "."]);
        self.git(&repo, &["commit", "-q", "-m", "initial"]);
        let dependencies: String = dependencies
            .iter()
            .map(|d| format!("{d} = \"1.0.0\"\n"))
            .collect();
        write(
            &self
                .root
                .join("registry/packages")
                .join(name)
                .join("1.0.0/package.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n\n[source]\ntype = \"git\"\n\
                 url = \"{}\"\n\n[build]\nsystem = \"cmake\"\n\n[dependencies]\n{dependencies}",
                repo.display()
            ),
        );
    }

    /// An application printing `mid_value()`, locked.
    fn project(&self, name: &str) -> PathBuf {
        let project = self.root.join(name);
        write(
            &project.join("crux.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
             [dependencies]\nmid = \"1.0.0\"\n",
        );
        write(
            &project.join("src/main.c"),
            "#include <stdio.h>\n#include <mid.h>\nint main(void) { printf(\"mid=%d\\n\", mid_value()); return 0; }\n",
        );
        self.ok(&project, "producer-home", &["lock"]);
        project
    }

    fn run(&self, dir: &Path, home: &str, args: &[&str]) -> Output {
        self.run_env(dir, home, args, &[])
    }

    fn run_env(&self, dir: &Path, home: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
        let home = self.root.join(home);
        fs::create_dir_all(&home).unwrap();
        Command::new(env!("CARGO_BIN_EXE_crux"))
            .args(args)
            .current_dir(dir)
            .env("CRUX_HOME", &home)
            .env("HOME", &home)
            .env_remove("XDG_CACHE_HOME")
            .env("CRUX_REGISTRY_PATH", self.root.join("registry"))
            .env("CRUX_CONFIG_PATH", home.join("config.toml"))
            .env_remove("CRUX_OFFLINE")
            .env_remove("CRUX_REGISTRIES_DIR")
            .env_remove("CMAKE_PREFIX_PATH")
            .env_remove("PKG_CONFIG_PATH")
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    #[track_caller]
    fn ok(&self, dir: &Path, home: &str, args: &[&str]) -> String {
        let output = self.run(dir, home, args);
        assert!(output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }

    #[track_caller]
    fn fails(&self, dir: &Path, home: &str, args: &[&str]) -> String {
        let output = self.run(dir, home, args);
        assert!(!output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }

    fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Builds in a producer project and publishes both packages.
    fn publish(&self) -> PathBuf {
        let producer = self.project("producer");
        let built = self.ok(&producer, "producer-home", &["install"]);
        assert_lacks(&built, "binary");
        let pushed = self.push(&producer, &self.cache());
        assert_has(&pushed, "[pushed] leaf 1.0.0");
        assert_has(&pushed, "[pushed] mid 1.0.0");
        producer
    }

    fn push(&self, producer: &Path, cache: &Path) -> String {
        let key = self.root.join("signing.key");
        self.ok(
            producer,
            "producer-home",
            &[
                "cache",
                "push",
                cache.to_str().unwrap(),
                "--key",
                key.to_str().unwrap(),
            ],
        )
    }

    /// A home whose user configuration is `caches` with `key` trusted.
    fn consumer_home(&self, name: &str, caches: &[&str], key: &str) -> String {
        let caches: Vec<String> = caches.iter().map(|c| format!("\"{c}\"")).collect();
        write(
            &self.root.join(name).join("binary-cache.toml"),
            &format!(
                "caches = [{}]\ntrusted_keys = [\"{key}\"]\n",
                caches.join(", ")
            ),
        );
        name.to_string()
    }

    fn trusting_home(&self) -> String {
        self.consumer_home(
            "consumer-home",
            &[self.cache().to_str().unwrap()],
            &self.public_key,
        )
    }

    /// The only entry directory of `package` in the cache.
    fn entry(&self, package: &str) -> PathBuf {
        let versions = self.cache().join("v1").join(package).join("1.0.0");
        let entries: Vec<_> = fs::read_dir(versions)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries[0].clone()
    }

    /// Replaces the archive of `package` with `entries` and signs a manifest
    /// that agrees with its size and digest: what a trusted but wrong or
    /// hostile publisher could produce.
    fn forge(&self, package: &str, entries: &[Forged]) {
        let entry = self.entry(package);
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gz);
        for forged in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            match forged {
                Forged::File(path, content) => {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_size(content.len() as u64);
                    // Written directly so that illegal paths are possible.
                    header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
                    header.set_cksum();
                    tar.append(&header, content.as_slice()).unwrap();
                }
                Forged::Symlink(path, target) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_size(0);
                    tar.append_link(&mut header, path, target).unwrap();
                }
            }
        }
        let archive = tar.into_inner().unwrap().finish().unwrap();
        fs::write(entry.join("archive.tar.gz"), &archive).unwrap();

        let mut manifest: toml::Table = self.manifest(package);
        let info = manifest["archive"].as_table_mut().unwrap();
        info.insert("size_bytes".into(), (archive.len() as i64).into());
        info.insert("sha256".into(), sha256(&archive).into());
        self.sign(package, &toml::to_string(&manifest).unwrap());
    }

    fn manifest(&self, package: &str) -> toml::Table {
        toml::from_str(&fs::read_to_string(self.entry(package).join("manifest.toml")).unwrap())
            .unwrap()
    }

    fn sign(&self, package: &str, manifest: &str) {
        let entry = self.entry(package);
        let key = PrivateKey::load(&self.root.join("signing.key")).unwrap();
        fs::write(entry.join("manifest.toml"), manifest).unwrap();
        fs::write(entry.join("manifest.sig"), key.sign(manifest.as_bytes())).unwrap();
    }

    /// The original files of `package`'s archive.
    fn originals(&self, package: &str) -> Vec<Forged> {
        let file = fs::File::open(self.entry(package).join("archive.tar.gz")).unwrap();
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        archive
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let path = entry.path().unwrap().to_str().unwrap().to_string();
                let mut content = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut content).unwrap();
                Forged::File(path, content)
            })
            .collect()
    }

    fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        for package in ["leaf", "mid"] {
            for name in ["manifest.toml", "manifest.sig", "archive.tar.gz"] {
                let path = self.entry(package).join(name);
                files.push((path.clone(), fs::read(path).unwrap()));
            }
        }
        files
    }
}

/// A name, the tampering, and the reason that must be reported.
type Case<'a> = (&'static str, Box<dyn Fn() + 'a>, &'static str);

#[derive(Clone)]
enum Forged {
    File(String, Vec<u8>),
    Symlink(String, String),
}

fn restore(snapshot: &[(PathBuf, Vec<u8>)]) {
    for (path, content) in snapshot {
        fs::write(path, content).unwrap();
    }
}

fn origin(project: &Path, package: &str) -> Option<String> {
    let versions = project.join(".crux/installed").join(package).join("1.0.0");
    fs::read_dir(versions)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|path| path.is_dir())
        .filter_map(|path| crux::install::read_binary_cache_origin(&path))
        .map(|origin| origin.key_id)
        .next()
}

#[test]
fn a_published_dependency_is_installed_elsewhere_and_links_and_runs() {
    let world = World::new("roundtrip");
    world.publish();
    let consumer = world.project("some/other/consumer");
    let home = world.trusting_home();

    let installed = world.ok(&consumer, &home, &["run", "--release"]);
    assert_has(&installed, "[binary]    leaf 1.0.0");
    assert_has(&installed, "[binary]    mid 1.0.0");
    assert_has(&installed, "from binary cache, key ");
    assert_has(&installed, "mid=11");
    assert_lacks(&installed, "warning:");
    assert!(
        !consumer.join(".crux/builds/leaf").exists(),
        "compiled leaf"
    );
    assert!(!consumer.join(".crux/builds/mid").exists(), "compiled mid");
    assert!(origin(&consumer, "leaf").is_some());

    // Later steps need no build directory.
    let again = world.ok(&consumer, &home, &["run", "--release"]);
    assert_has(&again, "2 installed [release]");
    let repeated = world.ok(&consumer, &home, &["install"]);
    assert_has(&repeated, "[binary]    mid 1.0.0");
    world.ok(&consumer, &home, &["integrate", "cmake"]);
    assert!(
        consumer
            .join(".crux/cmake/CruxDependencies.cmake")
            .is_file()
    );
    assert!(!consumer.join(".crux/builds/leaf").exists());

    // Turning the cache off replaces downloaded installations by built ones.
    let source = world.ok(
        &consumer,
        &home,
        &["build", "--release", "--no-binary-cache"],
    );
    assert_has(&source, "replacing: leaf");
    assert!(consumer.join(".crux/builds/leaf").exists());
    assert_eq!(origin(&consumer, "leaf"), None);
    assert_eq!(origin(&consumer, "mid"), None);
}

#[test]
fn without_a_configured_cache_and_key_nothing_changes() {
    let world = World::new("off");
    world.publish();
    let consumer = world.project("consumer");
    write(
        &world.root.join("no-keys/binary-cache.toml"),
        &format!("caches = [\"{}\"]\n", world.cache().display()),
    );
    for home in ["empty-home", "no-keys"] {
        let output = world.ok(&consumer, home, &["install", "--force"]);
        assert_lacks(&output, "binary");
        assert_lacks(&output, "from source");
    }
    assert_eq!(origin(&consumer, "leaf"), None);
}

#[test]
fn a_project_cannot_choose_caches_or_keys() {
    let world = World::new("project");
    world.publish();
    let consumer = world.project("consumer");
    let planted = format!(
        "caches = [\"{}\"]\ntrusted_keys = [\"{}\"]\n",
        world.cache().display(),
        world.public_key
    );
    write(&consumer.join(".crux/binary-cache.toml"), &planted);
    write(&consumer.join("binary-cache.toml"), &planted);
    let output = world.ok(&consumer, "clean-home", &["install"]);
    assert_lacks(&output, "binary");
    assert_eq!(origin(&consumer, "leaf"), None);

    // Even when the environment points the user directory into the project.
    let refused = world.fails(&consumer, "consumer/.crux", &["install"]);
    assert_has(&refused, "inside the project");
}

#[test]
fn entries_are_reproducible_and_verifiable() {
    let world = World::new("repro");
    let producer = world.publish();
    let second = world.root.join("second-cache");
    world.push(&producer, &second);
    for (path, content) in world.snapshot() {
        let other = second.join(path.strip_prefix(world.cache()).unwrap());
        assert_eq!(fs::read(&other).unwrap(), content, "{}", other.display());
    }
    assert_has(&world.push(&producer, &second), "[unchanged] leaf");

    let manifest = fs::read_to_string(world.entry("leaf").join("manifest.toml")).unwrap();
    assert_lacks(&manifest, world.root.to_str().unwrap());

    let cache = world.cache();
    let verify = ["cache", "verify", cache.to_str().unwrap()];
    let trusted = [&verify[..], &["--trusted-key", &world.public_key]].concat();
    assert_has(
        &world.ok(&producer, "v-home", &trusted),
        "2 valid, 0 invalid",
    );
    assert_has(&world.fails(&producer, "v-home", &verify), "no trusted key");

    let archive = world.entry("leaf").join("archive.tar.gz");
    fs::OpenOptions::new()
        .append(true)
        .open(&archive)
        .unwrap()
        .write_all(b"x")
        .unwrap();
    let bad = world.fails(&producer, "v-home", &trusted);
    assert_has(&bad, "1 valid, 1 invalid");
}

#[test]
fn tampered_entries_are_rejected_and_built_from_source() {
    let world = World::new("tamper");
    world.publish();
    let good = world.snapshot();
    let home = world.trusting_home();
    let consumer = world.project("consumer");
    let manifest = |package: &str| world.entry(package).join("manifest.toml");
    let flip = |path: PathBuf| {
        let mut bytes = fs::read(&path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        fs::write(path, bytes).unwrap();
    };
    let outside = world.root.join("escaped");

    // The same package from the same signer, built with other flags.
    let other = world.root.join("other-cache");
    let producer = world.project("other-producer");
    let flags = [("CFLAGS", "-DOTHER_BUILD=1")];
    let built = world.run_env(&producer, "producer-home", &["install"], &flags);
    assert!(built.status.success(), "{}", text(&built));
    world.push(&producer, &other);
    let other_entry = fs::read_dir(other.join("v1/leaf/1.0.0"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_ne!(other_entry.file_name(), world.entry("leaf").file_name());

    let cases: Vec<Case<'_>> = vec![
        (
            "manifest",
            Box::new(|| flip(manifest("leaf"))),
            "not signed by a trusted key",
        ),
        (
            "signature",
            Box::new(|| fs::write(world.entry("leaf").join("manifest.sig"), "00").unwrap()),
            "not signed by a trusted key",
        ),
        (
            "archive",
            Box::new(|| flip(world.entry("leaf").join("archive.tar.gz"))),
            "does not match the manifest",
        ),
        (
            "longer archive",
            Box::new(|| {
                let path = world.entry("leaf").join("archive.tar.gz");
                let mut bytes = fs::read(&path).unwrap();
                bytes.push(0);
                fs::write(path, bytes).unwrap();
            }),
            "larger than the",
        ),
        (
            "huge manifest",
            Box::new(|| fs::write(manifest("leaf"), vec![b'#'; 8 * 1024 * 1024 + 1]).unwrap()),
            "larger than the",
        ),
        (
            "huge signature",
            Box::new(|| {
                fs::write(world.entry("leaf").join("manifest.sig"), vec![b'0'; 300]).unwrap()
            }),
            "larger than the",
        ),
        (
            "missing archive",
            Box::new(|| fs::remove_file(world.entry("leaf").join("archive.tar.gz")).unwrap()),
            "has no 'archive.tar.gz'",
        ),
        (
            "another package's entry",
            Box::new(|| {
                for name in ["manifest.toml", "manifest.sig", "archive.tar.gz"] {
                    fs::copy(
                        world.entry("mid").join(name),
                        world.entry("leaf").join(name),
                    )
                    .unwrap();
                }
            }),
            "package name is not the one",
        ),
        (
            "another build's entry",
            Box::new(|| {
                for name in ["manifest.toml", "manifest.sig", "archive.tar.gz"] {
                    fs::copy(other_entry.join(name), world.entry("leaf").join(name)).unwrap();
                }
            }),
            "build fingerprint is not the one",
        ),
        (
            "another source",
            Box::new(|| {
                let mut table = world.manifest("leaf");
                table.insert(
                    "source_checksum".into(),
                    format!("sha256:{}", "0".repeat(64)).into(),
                );
                world.sign("leaf", &toml::to_string(&table).unwrap());
            }),
            "source checksum is not the one",
        ),
        (
            "extra file",
            Box::new(|| {
                let mut entries = world.originals("leaf");
                entries.push(Forged::File("include/evil.h".into(), b"x".to_vec()));
                world.forge("leaf", &entries);
            }),
            "rejected",
        ),
        (
            "swapped file",
            Box::new(|| {
                let mut entries = world.originals("leaf");
                entries[0] = Forged::File("include/evil.h".into(), b"x".to_vec());
                world.forge("leaf", &entries);
            }),
            "unlisted file",
        ),
        (
            "missing file",
            Box::new(|| world.forge("leaf", &world.originals("leaf")[1..])),
            "is missing",
        ),
        (
            "changed file",
            Box::new(|| {
                let mut entries = world.originals("leaf");
                if let Forged::File(_, content) = &mut entries[0] {
                    content[0] ^= 1;
                }
                world.forge("leaf", &entries);
            }),
            "differs from the manifest",
        ),
        (
            "path traversal",
            Box::new(|| {
                let mut entries = world.originals("leaf");
                entries[0] = Forged::File("../../../../../../escaped".into(), b"x".to_vec());
                world.forge("leaf", &entries);
            }),
            "path traversal",
        ),
        (
            "absolute symlink",
            Box::new(|| {
                let mut entries = world.originals("leaf");
                entries[0] = Forged::Symlink("include".into(), world.root.display().to_string());
                world.forge("leaf", &entries);
            }),
            "symlink",
        ),
        (
            "symlink escape",
            Box::new(|| {
                let mut entries = world.originals("leaf");
                entries[0] = Forged::Symlink("out".into(), "../../../../..".into());
                entries[1] = Forged::File("out/escaped".into(), b"x".to_vec());
                world.forge("leaf", &entries);
            }),
            "symlink",
        ),
    ];

    for (case, tamper, reason) in cases {
        restore(&good);
        tamper();
        let _ = fs::remove_dir_all(consumer.join(".crux/installed"));
        let _ = fs::remove_dir_all(consumer.join(".crux/builds"));
        let output = world.ok(&consumer, &home, &["install"]);
        println!("case: {case}");
        assert_has(&output, "rejected the binary cache entry for 'leaf 1.0.0'");
        assert_has(&output, reason);
        assert_has(&output, "[from source]");
        assert_eq!(origin(&consumer, "leaf"), None, "{case}");
        assert!(!outside.exists(), "{case} wrote outside staging");
        assert!(
            fs::read_dir(consumer.join(".crux/staging"))
                .unwrap()
                .next()
                .is_none(),
            "{case} left staging behind"
        );
    }

    // Strict mode turns a rejection into an error, by flag or configuration.
    restore(&good);
    flip(manifest("leaf"));
    let _ = fs::remove_dir_all(consumer.join(".crux/installed"));
    let _ = fs::remove_dir_all(consumer.join(".crux/builds"));
    let error = world.fails(&consumer, &home, &["install", "--strict-binary-cache"]);
    assert_has(&error, "error: rejected the binary cache entry");
    assert!(!consumer.join(".crux/builds/leaf").exists());
    let config = world.root.join(&home).join("binary-cache.toml");
    let relaxed = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{relaxed}strict = true\n")).unwrap();
    world.fails(&consumer, &home, &["build", "--release"]);
}

#[test]
fn an_untrusted_signer_is_rejected() {
    let world = World::new("untrusted");
    world.publish();
    world.ok(&world.root, "k-home", &["cache", "keygen", "other.key"]);
    let other = fs::read_to_string(world.root.join("other.key.pub")).unwrap();
    let home = world.consumer_home(
        "other-home",
        &[world.cache().to_str().unwrap()],
        other.trim(),
    );
    let consumer = world.project("consumer");
    let output = world.ok(&consumer, &home, &["install"]);
    assert_has(&output, "not signed by a trusted key");
    assert_eq!(origin(&consumer, "leaf"), None);

    // Revoking trust replaces what that key supplied.
    let trusted = world.trusting_home();
    let second = world.project("second");
    world.ok(&second, &trusted, &["run", "--release"]);
    assert!(origin(&second, "leaf").is_some());
    let revoked = world.ok(&second, &home, &["run", "--release"]);
    assert_has(&revoked, "replacing: leaf");
    assert_has(&revoked, "mid=11");
    assert_eq!(origin(&second, "leaf"), None);
}

#[test]
fn an_unreachable_or_empty_cache_means_a_source_build() {
    let world = World::new("unreachable");
    let empty = world.root.join("empty-cache");
    fs::create_dir_all(&empty).unwrap();
    let absent = world.root.join("no-such-cache");
    let consumer = world.project("consumer");
    let home = world.consumer_home(
        "consumer-home",
        &[
            "https://127.0.0.1:1/cache",
            absent.to_str().unwrap(),
            empty.to_str().unwrap(),
        ],
        &world.public_key,
    );
    let output = world.ok(&consumer, &home, &["install", "--strict-binary-cache"]);
    assert_has(&output, "'https://127.0.0.1:1/cache' is unreachable");
    // Reported once, not once per package.
    assert_eq!(output.matches("no-such-cache' is unreachable").count(), 1);
    assert_has(&output, "[from source]");
}

#[test]
fn keygen_protects_private_keys() {
    let world = World::new("keys");
    let key = world.root.join("signing.key");
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let secret = fs::read_to_string(&key).unwrap();
    let seed = secret.trim().rsplit(':').next().unwrap().to_string();

    let again = world.fails(&world.root, "k", &["cache", "keygen", "signing.key"]);
    assert_has(&again, "already exists");
    assert_eq!(fs::read_to_string(&key).unwrap(), secret);
    fs::remove_file(&key).unwrap();
    let public_left = world.fails(&world.root, "k", &["cache", "keygen", "signing.key"]);
    assert_has(&public_left, "already exists");
    assert!(!key.exists());

    let fresh = world.ok(&world.root, "k", &["cache", "keygen", "new.key"]);
    let new_secret = fs::read_to_string(world.root.join("new.key")).unwrap();
    assert_lacks(&fresh, new_secret.trim().rsplit(':').next().unwrap());
    assert_ne!(new_secret.trim().rsplit(':').next().unwrap(), seed);

    fs::set_permissions(
        world.root.join("new.key"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let producer = world.project("producer");
    let loose = world.fails(
        &producer,
        "producer-home",
        &["cache", "push", "../cache", "--key", "../new.key"],
    );
    assert_has(&loose, "chmod 600");
    assert_lacks(&loose, new_secret.trim().rsplit(':').next().unwrap());
}

#[test]
fn unshareable_installations_are_not_published() {
    let world = World::new("refuse");
    // Installs a file naming its own build directory.
    world.package(
        "leaky",
        &[],
        &[
            ("include/leaky.h", "int leaky(void);\n"),
            ("lib.c", "int leaky(void) { return 0; }\n"),
        ],
        "file(WRITE ${CMAKE_CURRENT_BINARY_DIR}/where.txt \"${CMAKE_CURRENT_BINARY_DIR}\")\n\
         install(FILES ${CMAKE_CURRENT_BINARY_DIR}/where.txt DESTINATION share)\n",
    );
    // A local path package is mutable.
    write(
        &world.root.join("local/CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\nproject(local LANGUAGES C)\n\
         add_library(local STATIC lib.c)\ninstall(TARGETS local ARCHIVE DESTINATION lib)\n",
    );
    write(
        &world.root.join("local/lib.c"),
        "int local(void) { return 0; }\n",
    );
    write(
        &world.root.join("local/package.toml"),
        "[package]\nname = \"local\"\nversion = \"1.0.0\"\n\n[build]\nsystem = \"cmake\"\n\n[dependencies]\n",
    );
    let producer = world.root.join("producer");
    write(
        &producer.join("crux.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
         [dependencies]\nleaky = \"1.0.0\"\nleaf = \"1.0.0\"\nlocal = { path = \"../local\" }\n",
    );
    world.ok(&producer, "producer-home", &["lock"]);
    // Installed before recording was configured.
    world.ok(&producer, "plain-home", &["install"]);
    let key = ["--key", "../signing.key"];
    let push = [&["cache", "push", "../cache"][..], &key].concat();
    let unrecorded = world.fails(&producer, "producer-home", &push);
    assert_has(&unrecorded, "its build was not recorded");

    world.ok(&producer, "producer-home", &["install", "--force"]);
    let pushed = world.fails(&producer, "producer-home", &push);
    assert_has(&pushed, "refusing to publish 'leaky 1.0.0'");
    assert_has(&pushed, "share/where.txt");
    assert_has(&pushed, "[skipped] local 1.0.0 (local path source)");
    assert_has(&pushed, "[pushed] leaf 1.0.0");
    assert!(!world.cache().join("v1/leaky/1.0.0").exists());
    assert!(!world.cache().join("v1/local").exists());
}

#[test]
fn a_meson_package_with_a_pc_file_round_trips() {
    let world = World::new("meson");
    let repo = world.root.join("src/mes");
    write(
        &repo.join("meson.build"),
        "project('mes', 'c', version: '1.0.0')\n\
         lib = static_library('mes', 'lib.c', install: true)\n\
         install_headers('mes.h')\n\
         import('pkgconfig').generate(lib, name: 'mes', description: 'mes')\n",
    );
    write(&repo.join("mes.h"), "int mid_value(void);\n");
    write(&repo.join("lib.c"), "int mid_value(void) { return 21; }\n");
    world.git(&repo, &["init", "-q", "-b", "main"]);
    world.git(&repo, &["add", "."]);
    world.git(&repo, &["commit", "-q", "-m", "initial"]);
    write(
        &world.root.join("registry/packages/mes/1.0.0/package.toml"),
        &format!(
            "[package]\nname = \"mes\"\nversion = \"1.0.0\"\n\n[source]\ntype = \"git\"\n\
             url = \"{}\"\n\n[build]\nsystem = \"meson\"\n\n[dependencies]\n",
            repo.display()
        ),
    );

    let project = |name: &str| {
        let project = world.root.join(name);
        write(
            &project.join("crux.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
             [dependencies]\nmes = \"1.0.0\"\n",
        );
        write(
            &project.join("src/main.c"),
            "#include <stdio.h>\n#include <mes.h>\nint main(void) { printf(\"mid=%d\\n\", mid_value()); return 0; }\n",
        );
        world.ok(&project, "producer-home", &["lock"]);
        project
    };
    let producer = project("producer");
    world.ok(&producer, "producer-home", &["install"]);
    assert_has(&world.push(&producer, &world.cache()), "[pushed] mes 1.0.0");

    let consumer = project("deeper/consumer");
    let home = world.trusting_home();
    let output = world.ok(&consumer, &home, &["run", "--release"]);
    assert_has(&output, "[binary]    mes 1.0.0");
    assert_has(&output, "mid=21");
    assert!(!consumer.join(".crux/builds/mes").exists());
}

#[test]
fn workspace_members_share_the_cache_of_their_root() {
    let world = World::new("workspace");
    let workspace = |name: &str| {
        let root = world.root.join(name);
        write(
            &root.join("crux.toml"),
            "[workspace]\nmembers = [\"apps/*\"]\n",
        );
        for (member, dependency) in [("low", "leaf"), ("high", "mid")] {
            write(
                &root.join(format!("apps/{member}/crux.toml")),
                &format!(
                    "[project]\nname = \"{member}\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
                     [dependencies]\n{dependency} = \"1.0.0\"\n"
                ),
            );
            write(
                &root.join(format!("apps/{member}/src/main.c")),
                &format!(
                    "#include <stdio.h>\n#include <{dependency}.h>\n\
                     int main(void) {{ printf(\"{member}=%d\\n\", {dependency}_value()); return 0; }}\n"
                ),
            );
        }
        world.ok(&root, "producer-home", &["lock"]);
        root
    };

    // A member installs, records and pushes only what it depends on, with
    // everything at the root.
    let producer = workspace("producer");
    let low = producer.join("apps/low");
    world.ok(&low, "producer-home", &["install"]);
    let records: Vec<String> = fs::read_dir(producer.join(".crux/installed/leaf/1.0.0"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains("build-record"))
        .map(|entry| fs::read_to_string(entry.path()).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    // Files naming any directory of the workspace must be refused.
    assert_has(&records[0], &format!("\"{}\"", producer.display()));
    let pushed = world.push(&low, &world.cache());
    assert_has(&pushed, "[pushed] leaf 1.0.0");
    assert_lacks(&pushed, "mid");
    world.ok(&producer.join("apps/high"), "producer-home", &["install"]);
    assert_has(&world.push(&producer, &world.cache()), "[pushed] mid 1.0.0");
    assert!(!low.join(".crux").exists());

    // Another workspace gets both without compiling them.
    let consumer = workspace("consumer");
    let home = world.trusting_home();
    let high = consumer.join("apps/high");
    let output = world.ok(&high, &home, &["run", "--release"]);
    assert_has(&output, "[binary]    leaf 1.0.0");
    assert_has(&output, "high=11");
    assert!(origin(&consumer, "mid").is_some());
    assert!(!consumer.join(".crux/builds").exists(), "compiled");
    assert!(!high.join(".crux").exists());

    // Settings anywhere in the workspace are refused, not only in the member.
    write(
        &consumer.join("planted/binary-cache.toml"),
        &fs::read_to_string(world.root.join(&home).join("binary-cache.toml")).unwrap(),
    );
    let cache = world.cache();
    for args in [
        &["install"][..],
        &["build"],
        &["build", "leaf"],
        &["cache", "verify", cache.to_str().unwrap()],
    ] {
        let refused = world.fails(&high, "consumer/planted", args);
        assert_has(&refused, "inside the project");
    }
}

/// Whether `bwrap` works here. `CRUX_REQUIRE_SANDBOX_TESTS` makes it a must.
fn sandbox_available(test: &str) -> bool {
    let works = Command::new("bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !works {
        assert!(
            std::env::var_os("CRUX_REQUIRE_SANDBOX_TESTS").is_none(),
            "{test}: bwrap cannot start a sandbox"
        );
        eprintln!("SKIPPED {test}: bwrap cannot start a sandbox");
    }
    works
}

#[test]
fn sandboxed_and_unsandboxed_builds_do_not_share_entries() {
    if !sandbox_available("sandboxed_and_unsandboxed_builds_do_not_share_entries") {
        return;
    }
    let world = World::new("sandbox");
    let home = world.trusting_home();
    world.publish();

    // Entries built without the sandbox are not used with it.
    let consumer = world.project("consumer");
    world.ok(&consumer, &home, &["install", "--sandbox"]);
    assert!(origin(&consumer, "leaf").is_none());
    assert!(origin(&consumer, "mid").is_none());

    // Entries built with it are, and only with it.
    let producer = world.project("sandboxed-producer");
    world.ok(&producer, "producer-home", &["install", "--sandbox"]);
    let sandboxed = world.root.join("sandboxed-cache");
    fs::create_dir_all(&sandboxed).unwrap();
    assert_has(&world.push(&producer, &sandboxed), "[pushed] mid 1.0.0");
    let home = world.consumer_home(
        "sandboxed-home",
        &[sandboxed.to_str().unwrap()],
        &world.public_key,
    );
    let consumer = world.project("sandboxed-consumer");
    let output = world.ok(&consumer, &home, &["run", "--release", "--sandbox"]);
    assert_has(&output, "[binary]    mid 1.0.0");
    assert_has(&output, "mid=11");
    assert!(!consumer.join(".crux/builds").exists(), "compiled");
    let plain = world.project("plain-consumer");
    world.ok(&plain, &home, &["install", "--no-sandbox"]);
    assert!(origin(&plain, "mid").is_none());

    // An unusable sandbox stops the command, whatever the cache holds.
    let tools = world.root.join("tools");
    fs::create_dir_all(&tools).unwrap();
    write(&tools.join("bwrap"), "#!/bin/sh\nexit 1\n");
    fs::set_permissions(tools.join("bwrap"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", tools.display(), std::env::var("PATH").unwrap());
    let blocked = world.project("blocked-consumer");
    let output = world.run_env(
        &blocked,
        &home,
        &["install", "--sandbox"],
        &[("PATH", path.as_str())],
    );
    assert!(!output.status.success(), "{}", text(&output));
    assert_has(&text(&output), "cannot start a sandbox");
    assert!(!blocked.join(".crux/installed").exists());
}
