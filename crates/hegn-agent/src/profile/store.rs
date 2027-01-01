//! Filesystem store for profile templates and the per-VM bundle layout.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use hegn_config::vm::VmConfig;
use hegn_config::{Config, Harness, presets, safe_profile_name};
use hegn_shared::text::{fish_quote_always, shell_quote_always as shell_quote};

use super::fs::{
    adopt_invoking_owner, ensure_usable_dir, repaired_warning, reset_dir, secure_dir, write_private,
};
use super::model::Profile;
use super::template::template;
use super::{BUNDLE_DIR, ENV_FILE, ENV_FISH_FILE, FILES_DIR, LOCAL_STATE, MANIFEST, SKILLS_DIR};

/// One named toolchain config as shown by `hegn vm profiles` and the TUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigEntry {
    /// Stable slug stored in `vm.toml`.
    pub slug: String,
    pub label: String,
    pub description: String,
    /// Whether this slug is a built-in preset.
    pub builtin: bool,
    /// Whether a user override exists at [`ProfileStore::config_path`].
    pub user_file: bool,
    pub path: PathBuf,
}

/// The effective profile of a VM after harness, presets and user overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub profile: Profile,
    /// Sources in merge order, e.g. `harness:opencode`, `config:rust`.
    pub sources: Vec<String>,
    pub warnings: Vec<String>,
}

impl ResolvedProfile {
    /// Effective config slugs in install order (including implicit `requires`).
    pub fn configs(&self) -> Vec<String> {
        self.sources
            .iter()
            .filter_map(|source| source.strip_prefix("config:").map(str::to_string))
            .collect()
    }
}

/// Filesystem store for profile templates.
#[derive(Debug, Clone)]
pub struct ProfileStore {
    dir: PathBuf,
}

impl ProfileStore {
    pub fn new(config: &Config) -> Self {
        Self {
            dir: config.profiles_dir.clone(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, harness: Harness) -> PathBuf {
        self.dir.join(format!("{}.toml", harness.slug()))
    }

    /// Write a template for every agent harness that does not have one yet.
    ///
    /// Existing files are never touched: profiles hold user secrets.
    pub fn write_templates(&self) -> Result<Vec<PathBuf>> {
        secure_dir(&self.dir)?;
        let mut written = Vec::new();
        for harness in Harness::ALL {
            let path = self.path(harness);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    continue;
                }
                Ok(_) => bail!(
                    "profile path {} exists but is not a regular file",
                    path.display()
                ),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed to inspect {}", path.display()));
                }
            }
            write_private(&path, template(harness).as_bytes())
                .with_context(|| format!("failed to write {}", path.display()))?;
            written.push(path);
        }
        Ok(written)
    }

    /// Whether at least one agent harness has no profile template yet.
    pub fn needs_templates(&self) -> bool {
        Harness::ALL.into_iter().any(|harness| {
            !fs::symlink_metadata(self.path(harness))
                .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
                .unwrap_or(false)
        })
    }

    /// Load a profile. A missing file yields the harness defaults, so upgrades
    /// keep working before the user runs `hegn config init`.
    ///
    /// Symlinks are refused even when they dangle: a broken link must not
    /// silently behave like "no profile".
    pub fn load(&self, harness: Harness) -> Result<Profile> {
        let path = self.path(harness);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Profile::for_harness(harness));
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed to inspect {}", path.display()));
            }
        };
        if metadata.file_type().is_symlink() {
            bail!("refusing symlinked profile {}", path.display());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read profile {}", path.display()))?;
        let profile: Profile = toml::from_str(&raw)
            .with_context(|| format!("failed to parse profile {}", path.display()))?;
        profile
            .validate()
            .with_context(|| format!("invalid profile {}", path.display()))?;
        Ok(profile)
    }

    /// Directory with user overrides for named toolchain configs.
    pub fn configs_dir(&self) -> PathBuf {
        self.dir.join("configs")
    }

    /// Path of the user override for one toolchain config.
    pub fn config_path(&self, slug: &str) -> PathBuf {
        self.configs_dir().join(format!("{slug}.toml"))
    }

    /// Built-in configs plus user files, sorted by slug.
    ///
    /// Files that cannot be used are skipped silently; use
    /// [`ProfileStore::list_configs_with_warnings`] to surface them.
    pub fn list_configs(&self) -> Result<Vec<ConfigEntry>> {
        Ok(self.list_configs_with_warnings()?.0)
    }

    /// [`ProfileStore::list_configs`] plus one warning per ignored file, so
    /// callers can report a broken config instead of dropping it silently.
    pub fn list_configs_with_warnings(&self) -> Result<(Vec<ConfigEntry>, Vec<String>)> {
        let mut ignored = Vec::new();
        let mut entries: Vec<ConfigEntry> = presets::PRESETS
            .iter()
            .map(|preset| {
                let path = self.config_path(preset.slug);
                ConfigEntry {
                    slug: preset.slug.to_string(),
                    label: preset.label.to_string(),
                    description: preset.description.to_string(),
                    builtin: true,
                    user_file: is_regular_file(&path),
                    path,
                }
            })
            .collect();

        let mut user_only = Vec::new();
        let dir = self.configs_dir();
        if let Ok(read_dir) = fs::read_dir(&dir) {
            for entry in read_dir {
                let entry = entry.with_context(|| format!("failed to read {}", dir.display()))?;
                let path = entry.path();
                if !is_regular_file(&path) {
                    if path.extension().is_some_and(|ext| ext == "toml") {
                        ignored.push(format!(
                            "ignoring profile config {}: not a regular file",
                            path.display()
                        ));
                    }
                    continue;
                }
                let Some(slug) = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".toml"))
                else {
                    continue;
                };
                if !safe_profile_name(slug) {
                    ignored.push(format!(
                        "ignoring profile config {}: '{slug}' is not a valid config name",
                        path.display()
                    ));
                    continue;
                }
                if presets::find(slug).is_some() {
                    continue;
                }
                user_only.push(ConfigEntry {
                    slug: slug.to_string(),
                    label: slug.to_string(),
                    description: "user config".to_string(),
                    builtin: false,
                    user_file: true,
                    path,
                });
            }
        }
        user_only.sort_by(|left, right| left.slug.cmp(&right.slug));
        entries.extend(user_only);
        Ok((entries, ignored))
    }

    /// Load one named config: the built-in preset (if any) plus a user
    /// override merged on top.
    pub fn load_named(&self, slug: &str) -> Result<Profile> {
        Ok(self.load_named_with_warnings(slug)?.0)
    }

    /// Resolve a VM's harness and configs into one effective profile.
    ///
    /// Merge order: harness, then every config in `vm.profiles` (implicit
    /// `requires` included), then the user override of each config.
    pub fn resolve(&self, vm: &VmConfig) -> Result<ResolvedProfile> {
        let mut seen = HashSet::new();
        for slug in &vm.profiles {
            if !safe_profile_name(slug) {
                bail!(
                    "VM profiles contains an invalid config name: {slug:?} \
                     (use lowercase letters, digits and '-')"
                );
            }
            if hegn_config::Harness::ALL
                .iter()
                .any(|harness| harness.slug() == slug)
            {
                bail!(
                    "VM profiles must not reuse the harness slug {slug:?}; \
                     the harness is selected separately"
                );
            }
            if !seen.insert(slug.clone()) {
                bail!("VM profiles contains the duplicate config {slug:?}");
            }
        }

        let requested: Vec<&str> = vm.profiles.iter().map(String::as_str).collect();
        let mut user_only = Vec::new();
        for slug in &requested {
            if presets::find(slug).is_none() {
                if is_regular_file(&self.config_path(slug)) {
                    user_only.push(*slug);
                } else {
                    bail!(
                        "unknown profile config '{slug}'; available configs: {}",
                        self.available_slugs()?.join(", ")
                    );
                }
            }
        }

        let builtin: Vec<&str> = requested
            .iter()
            .copied()
            .filter(|slug| presets::find(slug).is_some())
            .collect();
        let mut profile = match vm.harness {
            Some(harness) => self.load(harness)?,
            None => Profile::default(),
        };
        let mut sources = Vec::new();
        if let Some(harness) = vm.harness {
            sources.push(format!("harness:{}", harness.slug()));
        }
        let mut warnings = Vec::new();

        for preset in presets::resolve_order(&builtin)? {
            let (next, mut next_warnings) = self.load_named_with_warnings(preset.slug)?;
            merge_profile(
                &mut profile,
                next,
                &format!("config:{}", preset.slug),
                &mut warnings,
            );
            warnings.append(&mut next_warnings);
            sources.push(format!("config:{}", preset.slug));
        }
        for slug in user_only {
            let (next, mut next_warnings) = self.load_named_with_warnings(slug)?;
            merge_profile(&mut profile, next, &format!("config:{slug}"), &mut warnings);
            warnings.append(&mut next_warnings);
            sources.push(format!("config:{slug}"));
        }

        Ok(ResolvedProfile {
            profile,
            sources,
            warnings,
        })
    }

    fn available_slugs(&self) -> Result<Vec<String>> {
        Ok(self
            .list_configs()?
            .into_iter()
            .map(|entry| entry.slug)
            .collect())
    }

    fn load_named_with_warnings(&self, slug: &str) -> Result<(Profile, Vec<String>)> {
        if !safe_profile_name(slug) {
            bail!("invalid profile config name {slug:?}");
        }
        let mut profile = match presets::find(slug) {
            Some(preset) => Profile {
                packages: preset.packages.iter().map(|p| p.to_string()).collect(),
                environment: preset
                    .environment
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                update: preset.update.iter().map(|c| c.to_string()).collect(),
                ..Profile::default()
            },
            None => Profile::default(),
        };

        let path = self.config_path(slug);
        let mut warnings = Vec::new();
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("refusing symlinked profile config {}", path.display());
            }
            Ok(metadata) if metadata.is_file() => {
                let raw = fs::read_to_string(&path)
                    .with_context(|| format!("failed to read profile config {}", path.display()))?;
                let user: Profile = toml::from_str(&raw).with_context(|| {
                    format!("failed to parse profile config {}", path.display())
                })?;
                user.validate()
                    .with_context(|| format!("invalid profile config {}", path.display()))?;
                merge_profile(&mut profile, user, &format!("user:{slug}"), &mut warnings);
            }
            Ok(_) => bail!(
                "profile config path {} exists but is not a regular file",
                path.display()
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if presets::find(slug).is_none() {
                    bail!(
                        "unknown profile config '{slug}'; available configs: {}",
                        self.available_slugs()?.join(", ")
                    );
                }
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed to inspect {}", path.display()));
            }
        }
        Ok((profile, warnings))
    }
}

/// Union two profiles. Earlier files/skills win; conflicts become warnings.
fn merge_profile(
    target: &mut Profile,
    source: Profile,
    source_label: &str,
    warnings: &mut Vec<String>,
) {
    for package in source.packages {
        if !target.packages.iter().any(|existing| existing == &package) {
            target.packages.push(package);
        }
    }
    for (name, value) in source.environment {
        target.environment.insert(name, value);
    }
    for command in source.update {
        if !target.update.iter().any(|existing| existing == &command) {
            target.update.push(command);
        }
    }

    let mut file_targets: HashSet<String> = target
        .files
        .iter()
        .map(|file| file.target.clone())
        .collect();
    for file in source.files {
        if file_targets.insert(file.target.clone()) {
            target.files.push(file);
        } else {
            warnings.push(format!(
                "{source_label} file target {} is already provided by an earlier source; \
                 keeping the earlier entry",
                file.target
            ));
        }
    }

    let mut skill_targets: HashSet<String> = target
        .skills
        .iter()
        .map(|skill| skill.target.clone())
        .collect();
    for skill in source.skills {
        if skill_targets.insert(skill.target.clone()) {
            target.skills.push(skill);
        } else {
            warnings.push(format!(
                "{source_label} skill target {} is already provided by an earlier source; \
                 keeping the earlier entry",
                skill.target
            ));
        }
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
}

/// Deterministic path of the per-VM profile bundle exported to the guest.
///
/// This resolves the layout without writing profile files or copying skills;
/// callers that need the bundle contents use
/// [`super::sync::prepare_for_start`].
pub fn bundle_dir(config: &Config, vm: &VmConfig) -> Result<PathBuf> {
    Ok(ProfileLayout::new(config, vm)?.bundle_dir)
}

pub(super) struct ProfileLayout {
    root: PathBuf,
    pub(super) bundle_dir: PathBuf,
}

impl ProfileLayout {
    pub(super) fn new(config: &Config, vm: &VmConfig) -> Result<Self> {
        let root = vm.dir(&config.vms_dir).join("profile");
        let bundle_dir = root.join(BUNDLE_DIR);
        secure_dir(&root)?;
        secure_dir(&bundle_dir)?;
        Ok(Self { root, bundle_dir })
    }

    pub(super) fn files_dir(&self) -> PathBuf {
        self.bundle_dir.join(FILES_DIR)
    }

    pub(super) fn skills_dir(&self) -> PathBuf {
        self.bundle_dir.join(SKILLS_DIR)
    }

    pub(super) fn reset_files(&self) -> Result<bool> {
        reset_dir(&self.files_dir())
    }

    fn state_path(&self) -> PathBuf {
        self.root.join(LOCAL_STATE)
    }

    pub(super) fn load_state(&self) -> Option<ProfileState> {
        let raw = fs::read_to_string(self.state_path()).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// Write the bundle metadata and return warnings about repaired entries.
    pub(super) fn save(&self, state: &ProfileState, profile: &Profile) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        for dir in [self.files_dir(), self.skills_dir()] {
            if ensure_usable_dir(&dir)? {
                warnings.push(repaired_warning(&dir));
            }
        }
        let manifest = self.manifest_contents(state)?;
        let env = self.env_contents(profile);
        let env_fish = self.env_fish_contents(profile);
        write_private(&self.bundle_dir.join(MANIFEST), manifest.as_bytes())?;
        write_private(&self.bundle_dir.join(ENV_FILE), env.as_bytes())?;
        write_private(&self.bundle_dir.join(ENV_FISH_FILE), env_fish.as_bytes())?;
        let raw = serde_json::to_vec_pretty(state)?;
        write_private(&self.state_path(), &raw)?;
        adopt_invoking_owner(&self.bundle_dir)?;
        Ok(warnings)
    }

    pub(super) fn manifest_contents(&self, state: &ProfileState) -> Result<String> {
        let mut manifest = String::new();
        for file in &state.files {
            let bundle = self.files_dir().join(&file.bundle);
            if !bundle.exists() {
                continue;
            }
            manifest.push_str(&format!(
                "{}\t{}\t{}\t{}\n",
                file.kind, file.bundle, file.target, file.mode
            ));
        }
        for skill in &state.skills {
            let bundle = self.skills_dir().join(&skill.bundle);
            if !bundle.exists() {
                continue;
            }
            manifest.push_str(&format!("s\t{}\t{}\t0700\n", skill.bundle, skill.target));
        }
        Ok(manifest)
    }

    pub(super) fn env_contents(&self, profile: &Profile) -> String {
        if profile.environment.is_empty() {
            return String::new();
        }
        let mut env = String::from("# Generated by hegn from the harness profile.\n");
        for (name, value) in &profile.environment {
            env.push_str("export ");
            env.push_str(name);
            env.push('=');
            env.push_str(&shell_quote(value));
            env.push('\n');
        }
        env
    }

    pub(super) fn env_fish_contents(&self, profile: &Profile) -> String {
        if profile.environment.is_empty() {
            return String::new();
        }
        let mut env = String::from("# Generated by hegn from the harness profile.\n");
        for (name, value) in &profile.environment {
            env.push_str("set -gx ");
            env.push_str(name);
            env.push(' ');
            env.push_str(&fish_quote_always(value));
            env.push('\n');
        }
        env
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ProfileState {
    pub(super) version: u32,
    #[serde(default, with = "hegn_config::harness_serde")]
    pub(super) harness: Option<Harness>,
    /// Effective config slugs; missing in pre-profiles state files.
    #[serde(default)]
    pub(super) profiles: Vec<String>,
    pub(super) files: Vec<StoredFile>,
    pub(super) skills: Vec<StoredSkill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoredFile {
    pub(super) source: PathBuf,
    pub(super) target: String,
    pub(super) mode: String,
    pub(super) bundle: String,
    pub(super) kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoredSkill {
    pub(super) source: PathBuf,
    pub(super) target: String,
    pub(super) bundle: String,
    pub(super) sync_back: bool,
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn config(dir: &Path) -> Config {
        let mut config = Config::default();
        config.profiles_dir = dir.join("profiles");
        config.vms_dir = dir.join("vms");
        config.projects_root = dir.join("projects");
        fs::create_dir_all(&config.profiles_dir).unwrap();
        config
    }

    #[test]
    fn writes_private_templates_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        assert!(store.needs_templates());
        let written = store.write_templates().unwrap();
        assert_eq!(written.len(), Harness::ALL.len());
        assert!(!store.needs_templates());
        for path in &written {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // A user edit must survive a second `config init`.
        let opencode = store.path(Harness::Opencode);
        fs::write(&opencode, b"version = 1\npackages = [\"jq\"]\n").unwrap();
        assert!(store.write_templates().unwrap().is_empty());
        assert_eq!(
            fs::read(&opencode).unwrap(),
            b"version = 1\npackages = [\"jq\"]\n"
        );
    }

    #[test]
    fn refuses_symlinked_profile_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        let target = dir.path().join("real-profile.toml");
        fs::write(&target, b"version = 1\n").unwrap();
        let link = store.path(Harness::Opencode);
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = store.load(Harness::Opencode).unwrap_err().to_string();
        assert!(err.contains("refusing symlinked profile"), "{err}");
        let err = store.write_templates().unwrap_err().to_string();
        assert!(
            err.contains("not a regular file") || err.contains("refusing symlinked"),
            "{err}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"version = 1\n");
    }

    #[test]
    fn refuses_dangling_profile_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        let link = store.path(Harness::Opencode);
        std::os::unix::fs::symlink(dir.path().join("missing.toml"), &link).unwrap();

        let err = store.load(Harness::Opencode).unwrap_err().to_string();
        assert!(
            err.contains("refusing symlinked profile"),
            "a broken symlink must not read as 'no profile': {err}"
        );
    }

    #[test]
    fn save_reports_a_repaired_bundle_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::default()
        };
        vm.validate().unwrap();
        let layout = ProfileLayout::new(&config, &vm).unwrap();
        let skills = layout.skills_dir();
        fs::create_dir(&skills).unwrap();
        // Simulate a root-owned 0700 directory for the user who owns the parent.
        fs::set_permissions(&skills, fs::Permissions::from_mode(0o300)).unwrap();

        let state = ProfileState {
            version: crate::profile::PROFILE_VERSION,
            harness: vm.harness,
            profiles: Vec::new(),
            files: Vec::new(),
            skills: Vec::new(),
        };
        let profile = vm.harness.map(Profile::for_harness).unwrap_or_default();
        let warnings = layout.save(&state, &profile).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("root-run"), "{warnings:?}");
        assert_eq!(
            fs::metadata(layout.skills_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[test]
    fn load_rejects_profiles_with_unsafe_values() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        fs::create_dir_all(&config.profiles_dir).unwrap();
        fs::write(
            store.path(Harness::Opencode),
            b"version = 1\npackages = [\"git;reboot\"]\n",
        )
        .unwrap();
        let err = store.load(Harness::Opencode).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("invalid profile"), "{text}");
        assert!(text.contains("invalid package name"), "{text}");
    }

    fn config_vm(profiles: &[&str]) -> VmConfig {
        VmConfig {
            name: "demo".into(),
            harness: Some(Harness::Opencode),
            profiles: profiles.iter().map(|slug| slug.to_string()).collect(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn resolve_applies_preset_packages_and_user_environment_override() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        fs::create_dir_all(store.configs_dir()).unwrap();
        fs::write(
            store.config_path("rust"),
            b"version = 1\n[environment]\nCARGO_TERM_COLOR = \"never\"\n",
        )
        .unwrap();

        let resolved = store.resolve(&config_vm(&["rust"])).unwrap();
        assert!(
            resolved
                .profile
                .packages
                .iter()
                .any(|p| p == "build-essential")
        );
        assert!(resolved.profile.packages.iter().any(|p| p == "libssl-dev"));
        assert_eq!(
            resolved.profile.environment.get("CARGO_TERM_COLOR"),
            Some(&"never".to_string())
        );
        assert!(resolved.profile.environment.contains_key("RUSTUP_HOME"));
        assert_eq!(
            resolved.sources,
            vec!["harness:opencode".to_string(), "config:rust".to_string()]
        );
    }

    #[test]
    fn duplicate_file_targets_keep_the_earlier_source_and_warn() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        fs::create_dir_all(store.configs_dir()).unwrap();
        let source = dir.path().join("config.toml");
        fs::write(&source, b"x").unwrap();
        let harness_profile = format!(
            "version = 1\n[[files]]\nsource = {source:?}\ntarget = \"/root/.config/x\"\n",
            source = source.to_string_lossy()
        );
        fs::write(store.path(Harness::Opencode), harness_profile).unwrap();
        let user = format!(
            "version = 1\n[[files]]\nsource = {source:?}\ntarget = \"/root/.config/x\"\n",
            source = source.to_string_lossy()
        );
        fs::write(store.config_path("rust"), user).unwrap();

        let resolved = store.resolve(&config_vm(&["rust"])).unwrap();
        assert_eq!(resolved.profile.files.len(), 1, "the earlier target wins");
        assert!(
            resolved
                .warnings
                .iter()
                .any(|warning| warning.contains("/root/.config/x")),
            "{:?}",
            resolved.warnings
        );
    }

    #[test]
    fn unknown_configs_and_duplicates_are_hard_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);

        let err = store.resolve(&config_vm(&["zig"])).unwrap_err().to_string();
        assert!(err.contains("unknown profile config 'zig'"), "{err}");
        assert!(err.contains("rust"), "{err}");

        let err = store
            .resolve(&config_vm(&["rust", "rust"]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("duplicate"), "{err}");
    }

    #[test]
    fn user_configs_are_listed_after_the_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        fs::create_dir_all(store.configs_dir()).unwrap();
        fs::write(store.config_path("zig"), b"version = 1\n").unwrap();
        fs::write(store.config_path("rust"), b"version = 1\n").unwrap();

        let entries = store.list_configs().unwrap();
        assert_eq!(
            entries.first().map(|entry| entry.slug.as_str()),
            Some("rust")
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.slug == "zig" && !entry.builtin)
        );
        let rust = entries.iter().find(|entry| entry.slug == "rust").unwrap();
        assert!(rust.builtin && rust.user_file);
        assert_eq!(
            entries.last().map(|entry| entry.slug.as_str()),
            Some("zig"),
            "user-only configs are sorted after builtins"
        );
    }

    #[test]
    fn unusable_config_files_are_reported_instead_of_skipped_silently() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        fs::create_dir_all(store.configs_dir()).unwrap();
        fs::write(store.config_path("zig"), b"version = 1\n").unwrap();
        fs::write(store.config_path("two words"), b"version = 1\n").unwrap();
        fs::create_dir_all(store.config_path("subdir")).unwrap();
        fs::write(store.configs_dir().join("notes.txt"), b"hi\n").unwrap();

        let (entries, ignored) = store.list_configs_with_warnings().unwrap();
        assert!(entries.iter().any(|entry| entry.slug == "zig"));
        assert!(!entries.iter().any(|entry| entry.slug == "two words"));
        assert_eq!(ignored.len(), 2, "{ignored:?}");
        assert!(
            ignored
                .iter()
                .any(|w| w.contains("two words.toml") && w.contains("not a valid config name")),
            "{ignored:?}"
        );
        assert!(
            ignored
                .iter()
                .any(|w| w.contains("subdir.toml") && w.contains("not a regular file")),
            "{ignored:?}"
        );
        assert!(
            !ignored.iter().any(|w| w.contains("notes.txt")),
            "non-toml files are not configs: {ignored:?}"
        );
    }

    #[test]
    fn presets_contribute_update_commands_and_user_overrides_append_deduped() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        let rust = store.resolve(&config_vm(&["rust"])).unwrap();
        assert_eq!(
            rust.profile.update,
            vec![
                "RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo rustup update stable"
                    .to_string()
            ]
        );

        fs::create_dir_all(store.configs_dir()).unwrap();
        fs::write(
            store.config_path("rust"),
            b"version = 1\nupdate = [\"rustup update stable\", \"cargo install-update -a\"]\n",
        )
        .unwrap();
        let resolved = store.resolve(&config_vm(&["rust"])).unwrap();
        assert_eq!(
            resolved.profile.update.last().map(String::as_str),
            Some("cargo install-update -a")
        );
        assert_eq!(
            resolved
                .profile
                .update
                .iter()
                .filter(|c| c.as_str() == "rustup update stable")
                .count(),
            1,
            "duplicate commands are merged once"
        );

        let python = store.resolve(&config_vm(&["python"])).unwrap();
        assert_eq!(python.profile.update, vec!["uv self update".to_string()]);
        let node = store.resolve(&config_vm(&["node"])).unwrap();
        assert!(node.profile.update.is_empty());
    }

    #[test]
    fn old_state_files_without_profiles_still_load() {
        let state: ProfileState =
            serde_json::from_str(r#"{"version":1,"harness":"opencode","files":[],"skills":[]}"#)
                .unwrap();
        assert!(state.profiles.is_empty());
        assert_eq!(state.harness, Some(Harness::Opencode));
    }

    #[test]
    fn legacy_shell_state_reads_as_no_harness() {
        let state: ProfileState =
            serde_json::from_str(r#"{"version":1,"harness":"shell","files":[],"skills":[]}"#)
                .unwrap();
        assert_eq!(state.harness, None);
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["harness"], "none");
    }

    #[test]
    fn resolve_without_harness_skips_the_harness_layer() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        let vm = VmConfig {
            name: "demo".into(),
            harness: None,
            profiles: vec!["rust".into()],
            ..VmConfig::default()
        };
        let resolved = store.resolve(&vm).unwrap();
        assert_eq!(resolved.sources, vec!["config:rust".to_string()]);
        assert!(
            resolved
                .profile
                .packages
                .iter()
                .any(|package| package == "build-essential")
        );
        assert!(resolved.profile.skills.is_empty());
    }

    #[test]
    fn env_fish_contents_escape_quotes_backslashes_spaces_and_dollar() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::default()
        };
        let layout = ProfileLayout::new(&config, &vm).unwrap();
        let mut profile = Profile::default();
        profile
            .environment
            .insert("OPENAI_API_KEY".into(), "a b $HOME 'q' \\back".into());
        profile.environment.insert("EMPTY".into(), "".into());

        let fish = layout.env_fish_contents(&profile);
        assert_eq!(
            fish,
            "# Generated by hegn from the harness profile.\n\
             set -gx EMPTY ''\n\
             set -gx OPENAI_API_KEY 'a b $HOME \\'q\\' \\\\back'\n"
        );
        let posix = layout.env_contents(&profile);
        assert!(
            posix.contains("export EMPTY=''"),
            "POSIX env output stays unchanged: {posix}"
        );
    }

    #[test]
    fn save_writes_env_fish_next_to_env_sh() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::default()
        };
        let layout = ProfileLayout::new(&config, &vm).unwrap();
        let state = ProfileState {
            version: crate::profile::PROFILE_VERSION,
            harness: None,
            profiles: Vec::new(),
            files: Vec::new(),
            skills: Vec::new(),
        };
        let mut profile = Profile::default();
        profile
            .environment
            .insert("HELLO".into(), "world 'x'".into());
        layout.save(&state, &profile).unwrap();

        let fish = fs::read_to_string(layout.bundle_dir.join(ENV_FISH_FILE)).unwrap();
        assert_eq!(
            fish,
            "# Generated by hegn from the harness profile.\n\
             set -gx HELLO 'world \\'x\\''\n"
        );
        assert_eq!(
            fs::metadata(layout.bundle_dir.join(ENV_FISH_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn bundle_dir_is_the_deterministic_profile_bundle_path() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::default()
        };

        let path = bundle_dir(&config, &vm).unwrap();
        assert_eq!(path, config.vms_dir.join("demo/profile/bundle"));
        assert_eq!(path, bundle_dir(&config, &vm).unwrap());
        assert!(!path.join("manifest").exists());
    }
}
