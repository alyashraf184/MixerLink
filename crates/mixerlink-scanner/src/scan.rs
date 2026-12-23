//! The scan itself: find files, look at them in parallel, build the manifest.

use crate::bytes::read_small_file;
use crate::moduleinfo::{self, MAX_MODULEINFO_BYTES};
use crate::names::display_name;
use crate::nfo::{self, MAX_NFO_BYTES, NfoEntry};
use crate::pe::{PeError, PeFile, VersionInfo};
use crate::redact::Redactor;
use crate::system::{ScanRoots, is_local_path};
use crate::version::Version;
use crate::walk::{Notice, Visit, Walker};
use mixerlink_proto::limits::MAX_PLUGINS;
use mixerlink_proto::manifest::{FlInstall, PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::{List, Text};
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const MAX_CANDIDATES: usize = 20_000;
const MAX_WARNINGS: usize = 100;
const MAX_NFO_FILES: usize = 10_000;
const MAX_WORKERS: usize = 8;
/// Folders inside a VST3 bundle that hold the Windows program, best one first.
const BUNDLE_PLATFORMS: [&str; 5] = [
    "x86_64-win",
    "arm64ec-win",
    "arm64x-win",
    "arm64-win",
    "x86-win",
];

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Extra plugin folders chosen by the user. Network paths are refused.
    pub extra_dirs: Vec<PathBuf>,
    /// Overrides the FL Studio user data folder.
    pub fl_user_data: Option<PathBuf>,
    pub roots: ScanRoots,
}

impl Default for ScanOptions {
    /// Scans this PC.
    fn default() -> Self {
        Self {
            extra_dirs: Vec::new(),
            fl_user_data: None,
            roots: ScanRoots::system(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    /// `sample_rate`, `buffer_size` and `midi_ports_ready` are left for the app to fill in.
    pub manifest: SetupManifest,
    /// Plain sentences for the user, already redacted.
    pub warnings: Vec<String>,
    /// The scan was stopped early, so the manifest is incomplete.
    pub cancelled: bool,
}

struct Warnings<'a> {
    redactor: &'a Redactor,
    list: Vec<String>,
}

impl Warnings<'_> {
    fn add(&mut self, text: &str) {
        if self.list.len() < MAX_WARNINGS && !self.list.iter().any(|w| w == text) {
            self.list.push(text.to_owned());
        }
    }
    fn add_path(&mut self, text: &str, path: &Path) {
        let path = self.redactor.redact_path(path);
        self.add(&format!("{text}: {path}"));
    }
}

#[derive(Debug)]
enum Candidate {
    /// A plugin folder of FL Studio itself.
    Native(PathBuf, PluginKind),
    Dll(PathBuf),
    Vst3File(PathBuf),
    Vst3Bundle(PathBuf),
    Clap(PathBuf),
}

/// Paths are compared without the `\\?\` prefix and without regard to case, like Windows does.
fn path_key(path: &str) -> String {
    path.strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('/', "\\")
        .to_lowercase()
}

fn has_extension(path: &Path, wanted: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(wanted))
}

fn open_program(path: &Path) -> Result<PeFile<BufReader<File>>, PeError> {
    // Small buffer: we jump around and need few bytes at each place.
    PeFile::open(BufReader::with_capacity(1024, File::open(path)?))
}

/// The FL Studio user data folder that a scan with these options would use.
#[must_use]
pub fn fl_user_data_dir(options: &ScanOptions) -> Option<PathBuf> {
    options
        .fl_user_data
        .iter()
        .chain(&options.roots.fl_user_data)
        .find(|p| is_local_path(p) && p.is_dir())
        .cloned()
}

/// Scans this PC. Takes a moment, so call it from a background thread. Set `cancel` to stop.
#[must_use]
pub fn scan(options: &ScanOptions, cancel: &AtomicBool) -> ScanResult {
    let roots = &options.roots;
    let mut warnings = Warnings {
        redactor: &roots.redactor,
        list: Vec::new(),
    };

    let installs = find_fl_installs(&roots.fl_programs, &mut warnings);
    if installs.is_empty() {
        warnings.add("FL Studio was not found on this PC.");
    }

    let mut walker = Walker::new(cancel);
    let mut candidates = Vec::new();
    // Native plugins come with FL Studio, so only the newest install counts: that is the one
    // people normally open.
    if let Some((folder, _)) = installs.first() {
        candidates.extend(native_candidates(folder));
    }
    for (folder, _) in &installs {
        // Do not find the native plugins a second time while looking for VSTs.
        if let Ok(native) = folder.join(r"Plugins\Fruity").canonicalize() {
            walker.mark_seen(&native);
            for group in ["Generators", "Effects"] {
                walker.mark_seen(&native.join(group));
            }
        }
    }
    for dir in &options.extra_dirs {
        if !is_local_path(dir) {
            warnings.add_path("Skipped a folder that is not on this PC", dir);
        } else if !dir.is_dir() {
            warnings.add_path("Folder not found", dir);
        }
    }
    let plugin_dirs = options.extra_dirs.iter().chain(&roots.plugin_dirs);
    for dir in plugin_dirs.filter(|d| is_local_path(d)) {
        walker.walk(dir, |path, is_dir| classify(path, is_dir, &mut candidates));
    }
    report_notices(&mut walker, &mut warnings);
    if candidates.len() >= MAX_CANDIDATES {
        warnings.add("There are too many plugin files. Some were not checked.");
    }

    let database = fl_user_data_dir(options)
        .map(|dir| read_plugin_database(&dir, cancel))
        .unwrap_or_default();
    let context = Context {
        redactor: &roots.redactor,
        database: &database,
        fl_version: installs
            .first()
            .map(|(_, install)| install.version.as_str()),
    };
    let mut plugins = inspect_all(&candidates, &context, cancel, &mut warnings);
    plugins.sort_by_cached_key(sort_key);
    // The same plugin can be installed twice; one line is enough if nothing differs.
    plugins.dedup_by_key(|p| PluginEntry {
        location: None,
        ..p.clone()
    });
    if plugins.len() > MAX_PLUGINS {
        warnings.add("There are more plugins than MixerLink can share. The list was cut.");
    }

    tracing::debug!(
        installs = installs.len(),
        candidates = candidates.len(),
        plugins = plugins.len(),
        "scan finished"
    );
    ScanResult {
        manifest: SetupManifest {
            fl_installs: List::truncated(installs.into_iter().map(|(_, i)| i).collect()),
            os: Text::clean(&roots.os),
            arch: Text::clean(&roots.arch),
            plugins: List::truncated(plugins),
            ..SetupManifest::default()
        },
        warnings: warnings.list,
        cancelled: cancel.load(Ordering::Relaxed),
    }
}

fn sort_key(p: &PluginEntry) -> impl Ord + use<> {
    (
        p.name.to_lowercase(),
        p.format,
        p.version.clone(),
        p.is_64_bit,
        p.class_id.clone(),
        p.vendor.clone(),
        p.location.clone(),
    )
}

fn report_notices(walker: &mut Walker<'_>, warnings: &mut Warnings<'_>) {
    for notice in walker.notices.drain(..) {
        match notice {
            Notice::LinkSkipped(path) => warnings.add_path(
                "Skipped a linked folder. If your plugins are there, add its real location",
                &path,
            ),
            Notice::TooManyEntries => {
                warnings.add("The plugin folders contain too many files. Some were not checked.");
            }
        }
    }
}

/// Installs with their folder, newest first.
fn find_fl_installs(
    programs: &[PathBuf],
    warnings: &mut Warnings<'_>,
) -> Vec<(PathBuf, FlInstall)> {
    let mut seen = Vec::new();
    let mut installs = Vec::new();
    for program in programs.iter().filter(|p| is_local_path(p)) {
        let Ok(real) = program.canonicalize() else {
            continue;
        };
        let Some(folder) = real.parent().map(Path::to_path_buf) else {
            continue;
        };
        if seen.contains(&folder) {
            continue;
        }
        seen.push(folder.clone());
        let info = open_program(&real).and_then(|mut p| p.version_info());
        let Ok(info) = info else {
            warnings.add_path("FL Studio could not be read", &real);
            continue;
        };
        let version = info.file_version.unwrap_or_else(|| "unknown".to_owned());
        installs.push((
            folder,
            FlInstall {
                product: Text::clean(&product_name(&version)),
                version: Text::clean(&version),
            },
        ));
    }
    installs.sort_by_cached_key(|(_, i)| std::cmp::Reverse(Version::parse(&i.version)));
    installs
}

/// Made from the version instead of the folder name, which the user may have changed.
fn product_name(version: &str) -> String {
    match Version::parse(version).map(|v| v.major()) {
        Some(major @ 24..=99) => format!("FL Studio 20{major}"),
        Some(major) => format!("FL Studio {major}"),
        None => "FL Studio".to_owned(),
    }
}

fn native_candidates(fl_folder: &Path) -> Vec<Candidate> {
    let mut found = Vec::new();
    for (group, kind) in [
        ("Generators", PluginKind::Generator),
        ("Effects", PluginKind::Effect),
    ] {
        let folder = fl_folder.join("Plugins").join("Fruity").join(group);
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        found.extend(
            entries
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .take(1000)
                .map(|e| Candidate::Native(e.path(), kind)),
        );
    }
    found
}

fn classify(path: &Path, is_dir: bool, candidates: &mut Vec<Candidate>) -> Visit {
    let candidate = if has_extension(path, "vst3") {
        if is_dir {
            Candidate::Vst3Bundle(path.to_path_buf())
        } else {
            Candidate::Vst3File(path.to_path_buf())
        }
    } else if is_dir {
        return Visit::Enter;
    } else if has_extension(path, "dll") {
        Candidate::Dll(path.to_path_buf())
    } else if has_extension(path, "clap") {
        Candidate::Clap(path.to_path_buf())
    } else {
        return Visit::Done;
    };
    if candidates.len() < MAX_CANDIDATES {
        candidates.push(candidate);
    }
    Visit::Done
}

struct DatabaseEntry {
    entry: NfoEntry,
    kind: PluginKind,
}

/// Loads what FL Studio already knows, keyed by plugin file.
fn read_plugin_database(user_data: &Path, cancel: &AtomicBool) -> HashMap<String, DatabaseEntry> {
    let mut database = HashMap::new();
    let installed = user_data.join(r"Presets\Plugin database\Installed");
    for (group, kind) in [
        ("Generators", PluginKind::Generator),
        ("Effects", PluginKind::Effect),
    ] {
        let mut files = Vec::new();
        Walker::new(cancel).walk(&installed.join(group), |path, is_dir| {
            if !is_dir && has_extension(path, "nfo") && files.len() < MAX_NFO_FILES {
                files.push(path.to_path_buf());
            }
            Visit::Enter
        });
        for file in files {
            if cancel.load(Ordering::Relaxed) {
                return database;
            }
            let data = read_small_file(&file, MAX_NFO_BYTES).unwrap_or_default();
            for entry in nfo::parse(&data) {
                database.insert(path_key(&entry.path), DatabaseEntry { entry, kind });
            }
        }
    }
    database
}

struct Context<'a> {
    redactor: &'a Redactor,
    database: &'a HashMap<String, DatabaseEntry>,
    fl_version: Option<&'a str>,
}

/// Looks at every candidate, sharing the work between a few threads.
fn inspect_all(
    candidates: &[Candidate],
    context: &Context<'_>,
    cancel: &AtomicBool,
    warnings: &mut Warnings<'_>,
) -> Vec<PluginEntry> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut found = Vec::new();
        let mut unreadable = Vec::new();
        while !cancel.load(Ordering::Relaxed) {
            let Some(candidate) = candidates.get(next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            match context.inspect(candidate) {
                Ok(plugins) => found.extend(plugins),
                Err(path) => unreadable.push(path),
            }
        }
        (found, unreadable)
    };
    let helpers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
        .saturating_sub(1);
    let mut results = Vec::new();
    std::thread::scope(|scope| {
        // If a thread cannot be started, the others simply do more.
        let handles: Vec<_> = (0..helpers)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        results.push(work());
        for handle in handles {
            match handle.join() {
                Ok(result) => results.push(result),
                Err(_) => warnings.add("Part of the scan failed. The list may be incomplete."),
            }
        }
    });
    let mut plugins = Vec::new();
    let mut unreadable = Vec::new();
    for (found, failed) in results {
        plugins.extend(found);
        unreadable.extend(failed);
    }
    unreadable.sort();
    for path in unreadable {
        warnings.add_path("This plugin could not be read", path);
    }
    plugins
}

/// Raw facts about a plugin, before cleaning and redaction.
struct Facts<'a> {
    name: String,
    vendor: Option<String>,
    version: Option<String>,
    format: PluginFormat,
    kind: PluginKind,
    class_id: Option<String>,
    is_64_bit: Option<bool>,
    location: &'a Path,
}

impl Context<'_> {
    /// The plugins in one candidate, none if it is something else, or its path if it is broken.
    fn inspect<'c>(&self, candidate: &'c Candidate) -> Result<Vec<PluginEntry>, &'c Path> {
        match candidate {
            Candidate::Native(folder, kind) => Ok(self.native(folder, *kind).into_iter().collect()),
            Candidate::Dll(path) => Ok(self.vst2(path).into_iter().collect()),
            Candidate::Vst3File(path) => self.single_file(path, PluginFormat::Vst3),
            Candidate::Clap(path) => self.single_file(path, PluginFormat::Clap),
            Candidate::Vst3Bundle(folder) => self.bundle(folder),
        }
    }

    fn native(&self, folder: &Path, kind: PluginKind) -> Option<PluginEntry> {
        let name = folder.file_name()?.to_string_lossy().into_owned();
        let file = [format!("{name}_x64.dll"), format!("{name}.dll")]
            .into_iter()
            .map(|file| folder.join(file))
            .find(|file| file.is_file())?;
        let mut program = open_program(&file).ok()?;
        let info = program.version_info().unwrap_or_default();
        Some(PluginEntry {
            // Not redacted: these names are the same on every PC.
            name: Text::clean(&name),
            vendor: Some(Text::clean("Image-Line")),
            // Most native plugins have no version of their own; they change with FL Studio.
            version: info
                .file_version
                .as_deref()
                .or(self.fl_version)
                .map(Text::clean),
            format: PluginFormat::Native,
            kind,
            class_id: None,
            is_64_bit: program.is_64_bit(),
            location: Some(Text::clean(&self.redactor.redact_path(&file))),
        })
    }

    /// A `.dll` is a VST2 plugin only if it offers the VST2 start function. Everything else
    /// (helper libraries) is ignored without a warning.
    fn vst2(&self, path: &Path) -> Option<PluginEntry> {
        let mut program = open_program(path).ok()?;
        let is_plugin = ["VSTPluginMain", "main"]
            .iter()
            .any(|name| program.has_export(name).unwrap_or(false));
        if !is_plugin {
            return None;
        }
        let info = program.version_info().unwrap_or_default();
        let is_64_bit = program.is_64_bit();
        Some(self.described_by_file(path, path, info, is_64_bit, PluginFormat::Vst2))
    }

    fn single_file<'p>(
        &self,
        path: &'p Path,
        format: PluginFormat,
    ) -> Result<Vec<PluginEntry>, &'p Path> {
        let mut program = open_program(path).map_err(|_| path)?;
        let info = program.version_info().unwrap_or_default();
        let is_64_bit = program.is_64_bit();
        Ok(vec![
            self.described_by_file(path, path, info, is_64_bit, format),
        ])
    }

    fn bundle<'p>(&self, folder: &'p Path) -> Result<Vec<PluginEntry>, &'p Path> {
        let contents = folder.join("Contents");
        let program_path = folder.file_name().and_then(|name| {
            BUNDLE_PLATFORMS
                .iter()
                .map(|platform| contents.join(platform).join(name))
                .find(|path| path.is_file())
        });
        let program = program_path
            .as_deref()
            .and_then(|path| Some((path, open_program(path).ok()?)));
        let Some((program_path, mut program)) = program else {
            // For example a macOS bundle, or an uninstaller that left folders behind.
            return Err(folder);
        };
        let info = program.version_info().unwrap_or_default();
        let is_64_bit = program.is_64_bit();

        let classes = [
            contents.join("Resources").join("moduleinfo.json"),
            contents.join("moduleinfo.json"),
        ]
        .iter()
        .find_map(|path| moduleinfo::parse(&read_small_file(path, MAX_MODULEINFO_BYTES)?))
        .unwrap_or_default();
        if classes.is_empty() {
            let format = PluginFormat::Vst3;
            return Ok(vec![self.described_by_file(
                program_path,
                folder,
                info,
                is_64_bit,
                format,
            )]);
        }
        Ok(classes
            .into_iter()
            .map(|class| {
                self.entry(Facts {
                    name: class.name,
                    vendor: class.vendor.or_else(|| info.company.clone()),
                    version: class.version.or_else(|| info.file_version.clone()),
                    format: PluginFormat::Vst3,
                    kind: class.kind,
                    class_id: class.class_id,
                    is_64_bit,
                    location: folder,
                })
            })
            .collect())
    }

    /// For files that say little about themselves: FL Studio's database first, then the
    /// version details, then the file name.
    fn described_by_file(
        &self,
        program: &Path,
        location: &Path,
        info: VersionInfo,
        is_64_bit: Option<bool>,
        format: PluginFormat,
    ) -> PluginEntry {
        let known = self.database.get(&path_key(&program.to_string_lossy()));
        let details = known.map(|k| &k.entry);
        let stem = location.file_stem().unwrap_or_default().to_string_lossy();
        self.entry(Facts {
            name: details
                .and_then(|d| d.name.clone())
                .unwrap_or_else(|| display_name(&stem)),
            vendor: details.and_then(|d| d.vendor.clone()).or(info.company),
            version: info.file_version,
            format,
            kind: known.map_or(PluginKind::Unknown, |k| k.kind),
            class_id: details.and_then(|d| d.class_id.clone()),
            is_64_bit,
            location,
        })
    }

    fn entry(&self, facts: Facts<'_>) -> PluginEntry {
        let words = |text: &str| self.redactor.redact_words(text);
        let optional = |text: Option<String>| text.filter(|t| !t.trim().is_empty());
        PluginEntry {
            name: Some(Text::clean(&words(&facts.name)))
                .filter(|name: &Text<96>| !name.is_empty())
                .unwrap_or_else(|| Text::clean("Unnamed plugin")),
            vendor: optional(facts.vendor).map(|v| Text::clean(&words(&v))),
            version: optional(facts.version).map(|v| Text::clean(&words(&v))),
            format: facts.format,
            kind: facts.kind,
            class_id: facts.class_id.map(|id| Text::clean(&id)),
            is_64_bit: facts.is_64_bit,
            location: Some(Text::clean(&self.redactor.redact_path(facts.location))),
        }
    }
}
