//! The patch chain: a priority-ordered set of MPQ archives, read through `benilla-mpq`, composed
//! from the `Data` folder by the client's [`ArchiveLayout`]. A read resolves a name to the
//! highest-priority archive holding it, so a patch wins; base archives carry no `(listfile)`, so
//! resolution is by name hash.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use benilla_mpq::Archive;

use crate::locale::{self, ClientLocale};

/// How the client composes its patch chain from the `Data` folder. Paths are relative to `Data`,
/// `/`-separated, matched case-insensitively; [`LOCALE`] is the client's locale code.
struct ArchiveLayout {
    /// Diagnostic name and data interpretation must follow the same selected layout.
    version: &'static str,
    tbc: bool,
    /// The base archives, lowest priority first.
    base: &'static [BaseArchive],
    /// Patches mounted by name above the base, lowest priority first.
    patches: &'static [&'static str],
    /// Patch globs (`?` is exactly one character). Every match mounts above [`Self::patches`],
    /// ascending by case-folded `\`-separated path.
    patch_globs: &'static [&'static str],
    /// Archives the reference mounts with a mechanism benilla does not implement: present, they
    /// fail the chain rather than be skipped.
    unsupported: &'static [&'static str],
}

/// One base archive of an [`ArchiveLayout`].
struct BaseArchive {
    path: &'static str,
    /// The reference fails to start without it.
    required: bool,
}

/// The locale placeholder in an [`ArchiveLayout`] path.
const LOCALE: &str = "{locale}";

const fn optional(path: &'static str) -> BaseArchive {
    BaseArchive {
        path,
        required: false,
    }
}

const fn required(path: &'static str) -> BaseArchive {
    BaseArchive {
        path,
        required: true,
    }
}

/// The client's layout when `Data\common.MPQ` exists (without it the client falls back to the 1.x
/// names, which no 3.3.5a install ships). The mounter walks the table from priority 63 down, so the
/// table reads highest first; this list is it reversed, the entries for that mode only. `common`,
/// `locale-*` and `speech-*` are required ("Failed to open archive"); the rest are skipped when
/// missing. Patches start at 64: `patch-<loc>.MPQ`, `patch.MPQ`, then both globs' matches by full
/// path, sorted descending with `strnicmp` and mounted walking backwards.
const LEGACY_LAYOUT: ArchiveLayout = ArchiveLayout {
    version: "3.3.5a (12340)",
    tbc: false,
    base: &[
        optional("{locale}/lichking-speech-{locale}.MPQ"),
        optional("{locale}/expansion-speech-{locale}.MPQ"),
        optional("{locale}/lichking-locale-{locale}.MPQ"),
        optional("{locale}/expansion-locale-{locale}.MPQ"),
        required("{locale}/speech-{locale}.MPQ"),
        required("{locale}/locale-{locale}.MPQ"),
        optional("common-2.MPQ"),
        required("common.MPQ"),
        optional("lichking.MPQ"),
        optional("expansion.MPQ"),
    ],
    patches: &["{locale}/patch-{locale}.MPQ", "patch.MPQ"],
    patch_globs: &["patch-?.MPQ", "{locale}/patch-{locale}-?.MPQ"],
    // Mounted above the patches and overlaid into each of them.
    unsupported: &["alternate.MPQ"],
};

// 2.4.3 mounts the localized patch pair above the general patch pair.
const TBC_LAYOUT: ArchiveLayout = ArchiveLayout {
    version: "2.4.3 (8606)",
    tbc: true,
    base: &[
        required("common.MPQ"),
        required("expansion.MPQ"),
        optional("{locale}/base-{locale}.MPQ"),
        required("{locale}/locale-{locale}.MPQ"),
        optional("{locale}/speech-{locale}.MPQ"),
        optional("{locale}/expansion-locale-{locale}.MPQ"),
        optional("{locale}/expansion-speech-{locale}.MPQ"),
    ],
    patches: &[
        "patch.MPQ",
        "patch-2.MPQ",
        "{locale}/patch-{locale}.MPQ",
        "{locale}/patch-{locale}-2.MPQ",
    ],
    patch_globs: &[],
    unsupported: &["alternate.MPQ", "lichking.MPQ"],
};

/// One entry from a chain listing: an internal path and its uncompressed size.
pub struct ChainEntry {
    pub name: String,
    pub size: u64,
}

/// A priority-ordered patch chain of MPQ archives (`Clone + Send + Sync`; reads are `&self` and lock-free).
#[derive(Clone)]
pub struct Chain {
    /// Ascending priority: later archives win.
    archives: Vec<Archive>,
    /// The locale the archives run as, which picks the DBC string slot ([`Chain::read`]).
    locale: ClientLocale,
    layout: &'static ArchiveLayout,
}

/// Whether `path` matches `pattern` as the reference's `FindFirstFileW` glob does: any case, `?` exactly one character other than a separator, so `patch-10.MPQ`
/// never matches `patch-?.MPQ`.
fn glob_match(pattern: &str, path: &str) -> bool {
    pattern.len() == path.len()
        && pattern
            .bytes()
            .zip(path.bytes())
            .all(|(p, c)| (p == b'?' && c != b'/') || p.eq_ignore_ascii_case(&c))
}

/// The reference's mount order over a `Data` listing, ascending priority: `layout`'s base
/// archives, its named patches, then every patch-glob match by case-folded `\`-separated path
/// (the reference sorts descending with `strnicmp` and walks backwards). `files` are
/// paths relative to `Data`, `/`-separated; they match case-insensitively and come back as found
/// on disk. A missing required archive, or a present unsupported one, is an error.
fn mount_order(layout: &ArchiveLayout, files: &[String], locale: &str) -> Result<Vec<String>> {
    let named = |p: &str| p.replace(LOCALE, locale);
    let find = |want: &str| {
        let want = named(want);
        files
            .iter()
            .find(|f| f.eq_ignore_ascii_case(&want))
            .cloned()
    };
    if let Some(found) = layout.unsupported.iter().find_map(|u| find(u)) {
        bail!("{found} is mounted by a mechanism benilla does not implement");
    }
    let mut order = Vec::new();
    for base in layout.base {
        match find(base.path) {
            Some(found) => order.push(found),
            None if base.required => bail!("the required archive {} is missing", named(base.path)),
            None => {}
        }
    }
    order.extend(layout.patches.iter().filter_map(|p| find(p)));
    let globs: Vec<String> = layout.patch_globs.iter().map(|g| named(g)).collect();
    let mut patches: Vec<String> = files
        .iter()
        .filter(|f| globs.iter().any(|g| glob_match(g, f)))
        .cloned()
        .collect();
    patches.sort_by_key(|f| f.replace('/', "\\").to_ascii_lowercase());
    order.extend(patches);
    Ok(order)
}

/// The names in `dir` of the entries that are files (`want_files`) or folders, sorted, as
/// `read_dir` order is arbitrary and case-variant ties must resolve deterministically.
fn list(dir: &Path, want_files: bool) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .with_context(|| format!("listing {}", dir.display()))?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            // `path().is_file()` follows symlinks (`read_dir`'s file_type doesn't).
            let path = entry.path();
            let keep = if want_files {
                path.is_file()
            } else {
                path.is_dir()
            };
            keep.then(|| entry.file_name())
        })
        .filter_map(|name| name.into_string().ok())
        .collect();
    names.sort();
    Ok(names)
}

/// The locale folder of a `Data` directory: the subfolder `Chain::open` mounts the locale archives
/// from, which is also the loose-file alternate (`Data\<locale>\`).
pub fn data_locale(path: &Path) -> Result<String> {
    Chain::resolve_locale(path, locale::wanted()).map(str::to_string)
}

impl Chain {
    /// Validate the 8606 layout before the launcher contacts a realm or creates a character.
    /// This checks filenames only. [`Self::open_tbc`] opens the archives at startup.
    pub fn resolve_tbc_locale(path: &Path, wanted: &str) -> Result<&'static str> {
        let (files, _) = data_listing(path)?;
        tbc_locale(&files, wanted)
            .with_context(|| format!("{} is not a 2.4.3 (8606) Data folder", path.display()))
    }

    /// Select the installed locale before the login handshake, without opening the archives.
    pub fn resolve_locale(path: &Path, wanted: &str) -> Result<&'static str> {
        let (files, _) = data_listing(path)?;
        locale::resolve(&files, wanted).context("no locale folder holds the locale archives")
    }
}

fn tbc_locale(files: &[String], wanted: &str) -> Result<&'static str> {
    let folder =
        locale::resolve(files, wanted).context("no locale folder holds the locale archives")?;
    mount_order(&TBC_LAYOUT, files, folder)?;
    Ok(folder)
}

/// A `Data` directory's files, its subfolders' as `dir/file`, and its subfolders.
fn data_listing(path: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let mut files = list(path, true)?;
    let dirs = list(path, false)?;
    for dir in &dirs {
        files.extend(
            list(&path.join(dir), true)?
                .into_iter()
                .map(|f| format!("{dir}/{f}")),
        );
    }
    Ok((files, dirs))
}

impl Chain {
    /// Open the shared engine's legacy layout or a single archive.
    /// The 8606 client uses [`Self::open_tbc`] and its tools use [`Self::open_tbc_data`].
    ///
    /// Deviation: an archive that fails to open is an error, where the reference logs
    /// `"Failed to open archive"` and goes on, because a skipped corrupt archive surfaces only as
    /// missing files far downstream.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_locale(path, locale::wanted())
    }

    /// [`Chain::open`] for a `locale` CVar value of the caller's.
    pub fn open_locale(path: &Path, wanted: &str) -> Result<Self> {
        if !path.is_dir() {
            return Self::open_archive(path, &LEGACY_LAYOUT);
        }
        Self::open_directory(path, wanted, &LEGACY_LAYOUT)
    }

    fn open_archive(path: &Path, layout: &'static ArchiveLayout) -> Result<Self> {
        let archive =
            Archive::open(path).with_context(|| format!("opening MPQ {}", path.display()))?;
        Ok(Self {
            archives: vec![archive],
            locale: ClientLocale::lone_archive(),
            layout,
        })
    }

    /// Open a build 8606 installation. DBCs keep their original locale slots.
    pub fn open_tbc(path: &Path, wanted: &str) -> Result<Self> {
        Self::open_directory(path, wanted, &TBC_LAYOUT)
    }

    /// Open the same 8606 data as the launcher for inspection, without searching legacy installs.
    /// An explicit tool argument may also name a single MPQ. The environment always names a directory.
    pub fn open_tbc_data(path: Option<&Path>) -> Result<Self> {
        let configured;
        let path = match path {
            Some(path) if path.is_file() => return Self::open_archive(path, &TBC_LAYOUT),
            Some(path) => path,
            None => {
                configured = std::env::var_os("BENILLA_TBC_LOCAL_DATA")
                    .filter(|value| !value.is_empty())
                    .context("Set BENILLA_TBC_LOCAL_DATA to a 2.4.3 (8606) Data directory")?;
                Path::new(&configured)
            }
        };
        let wanted = std::env::var("BENILLA_TBC_LOCALE").unwrap_or_else(|_| "enUS".into());
        Self::open_tbc(path, &wanted)
    }

    fn open_directory(path: &Path, wanted: &str, layout: &'static ArchiveLayout) -> Result<Self> {
        let version = layout.version;
        let wrong_install = || format!("{} is not a {version} Data folder", path.display());
        let (files, _) = data_listing(path)?;
        let folder = locale::resolve(&files, wanted)
            .context("no locale folder holds the locale archives")
            .with_context(wrong_install)?;
        let order = mount_order(layout, &files, folder).with_context(wrong_install)?;
        let mut archives = Vec::new();
        for name in order {
            let mpq = path.join(&name);
            archives
                .push(Archive::open(&mpq).with_context(|| format!("opening {}", mpq.display()))?);
        }
        if archives.is_empty() {
            bail!("no known {version} MPQs found in {}", path.display());
        }
        let mut chain = Self {
            archives,
            locale: ClientLocale::lone_archive(),
            layout,
        };
        // Read through the chain the way the client's profile reader goes through its file layer.
        let ini = chain.read("Wow.ini").ok();
        chain.locale = ClientLocale::from_ini(folder, locale::existing(&files), ini.as_deref());
        Ok(chain)
    }

    /// The locale these archives run as.
    pub fn locale(&self) -> &ClientLocale {
        &self.locale
    }

    pub(crate) fn is_tbc(&self) -> bool {
        self.layout.tbc
    }

    /// The highest-priority archive with an entry for `name`, a delete marker included, as a
    /// tombstone shadows every lower copy: check [`Archive::is_delete_marker`] for a readable file.
    fn resolve(&self, name: &str) -> Option<&Archive> {
        self.archives.iter().rev().find(|a| a.contains(name))
    }

    /// The mounted archives' paths, lowest priority first.
    pub fn archive_paths(&self) -> impl Iterator<Item = &Path> {
        self.archives.iter().map(Archive::path)
    }

    /// Whether `name` (`/` or `\`, any case) is a readable file, not a delete marker.
    pub fn contains(&self, name: &str) -> bool {
        self.resolve(name)
            .is_some_and(|a| !a.is_delete_marker(name))
    }

    /// The path of the archive `name` resolves to, for debugging and extraction.
    pub fn find_file_archive(&self, name: &str) -> Option<&Path> {
        self.resolve(name).map(|a| a.path())
    }

    /// Read a file by internal path (`/` or `\`) from its winning archive.
    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let archive = self.archive_for(name)?;
        let mut bytes = archive
            .read_file(name)
            .with_context(|| format!("reading {name} from {}", archive.path().display()))?;
        if !self.is_tbc() {
            locale::localize_dbc(name, &mut bytes, self.locale.index);
        }
        Ok(bytes)
    }

    /// The archive `name` reads from, as a cheap handle: a caller holding the chain behind a lock
    /// looks the file up under it and reads (`Archive::open_file`) after releasing it. No I/O.
    pub fn archive_for(&self, name: &str) -> Result<Archive> {
        let archive = self
            .resolve(name)
            .ok_or_else(|| anyhow!("file not in patch chain: {name}"))?;
        // A tombstone deletes the path from the composite: not found, never a stale lower copy.
        if archive.is_delete_marker(name) {
            bail!(
                "file deleted from patch chain: {name} (tombstoned by {})",
                archive.path().display()
            );
        }
        Ok(archive.clone())
    }

    /// `&mut` alias of [`Chain::read`] for call sites that thread a `&mut Chain`.
    pub fn read_file(&mut self, name: &str) -> Result<Vec<u8>> {
        self.read(name)
    }

    /// The chain's named files with sizes, for development and extraction; a file in no listfile
    /// (most of `texture.MPQ`) is readable by name but not listed. Unions every archive's
    /// `(listfile)`, as each names only its own files; sizes come from the winning archive.
    pub fn list(&self) -> Result<Vec<ChainEntry>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for archive in &self.archives {
            let Ok(listfile) = archive.read_file("(listfile)") else {
                continue;
            };
            for raw in String::from_utf8_lossy(&listfile).split([';', '\r', '\n']) {
                let name = raw.trim();
                // Dedupe the way MPQ hashing compares names: any case, `/` and `\` alike.
                if name.is_empty() || !seen.insert(name.replace('/', "\\").to_ascii_lowercase()) {
                    continue;
                }
                if let Some(a) = self.resolve(name) {
                    // A tombstoned path is not a file in the composite.
                    if a.is_delete_marker(name) {
                        continue;
                    }
                    out.push(ChainEntry {
                        name: name.to_string(),
                        size: a.file_size(name).unwrap_or(0) as u64,
                    });
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn wotlk() -> &'static ArchiveLayout {
        &LEGACY_LAYOUT
    }

    #[test]
    fn tbc_chinese_patches_override_global_patches() {
        let files = owned(&[
            "zhCN/patch-zhCN-2.MPQ",
            "patch-2.MPQ",
            "zhCN/backup-zhCN.MPQ",
            "expansion.MPQ",
            "zhCN/locale-zhCN.MPQ",
            "zhCN/patch-zhCN.MPQ",
            "common.MPQ",
            "patch.MPQ",
        ]);
        assert_eq!(
            mount_order(&TBC_LAYOUT, &files, "zhCN").unwrap(),
            owned(&[
                "common.MPQ",
                "expansion.MPQ",
                "zhCN/locale-zhCN.MPQ",
                "patch.MPQ",
                "patch-2.MPQ",
                "zhCN/patch-zhCN.MPQ",
                "zhCN/patch-zhCN-2.MPQ",
            ])
        );
    }

    #[test]
    fn tbc_preflight_requires_the_expansion_and_rejects_a_mixed_install() {
        let mut files = owned(&["common.MPQ", "zhCN/locale-zhCN.MPQ"]);
        assert!(tbc_locale(&files, "zhCN").is_err());
        files.push("expansion.MPQ".into());
        assert_eq!(tbc_locale(&files, "enUS").unwrap(), "zhCN");
        files.push("LichKing.mpq".into());
        assert!(tbc_locale(&files, "zhCN").is_err());
    }

    #[test]
    fn tbc_rejects_wrath_archives() {
        assert!(mount_order(&TBC_LAYOUT, &wotlk_install(), "enUS").is_err());
    }

    #[test]
    fn patch_glob_matches_exactly_one_character_case_insensitively() {
        let is_patch_glob_match = |name| glob_match("patch-?.MPQ", name);
        assert!(is_patch_glob_match("patch-2.MPQ"));
        assert!(is_patch_glob_match("patch-3.MPQ"));
        assert!(is_patch_glob_match("PATCH-A.mpq"));
        assert!(!is_patch_glob_match("patch-.MPQ"));
        assert!(!is_patch_glob_match("patch-10.MPQ"));
        assert!(!is_patch_glob_match("patch-33.MPQ"));
        assert!(!is_patch_glob_match("patch.MPQ"));
        assert!(!is_patch_glob_match("patch-2.MPQ.bak"));
        assert!(!is_patch_glob_match("mypatch-2.MPQ"));
        assert!(!glob_match("a?b", "a/b"));
    }

    /// The `wotlk-original` install's `Data` listing, the locale folder's loose files included.
    fn wotlk_install() -> Vec<String> {
        owned(&[
            "common-2.MPQ",
            "common.MPQ",
            "expansion.MPQ",
            "lichking.MPQ",
            "patch-2.MPQ",
            "patch-3.MPQ",
            "patch.MPQ",
            "enUS/backup-enUS.MPQ",
            "enUS/base-enUS.MPQ",
            "enUS/expansion-locale-enUS.MPQ",
            "enUS/expansion-speech-enUS.MPQ",
            "enUS/lichking-locale-enUS.MPQ",
            "enUS/lichking-speech-enUS.MPQ",
            "enUS/locale-enUS.MPQ",
            "enUS/patch-enUS-2.MPQ",
            "enUS/patch-enUS-3.MPQ",
            "enUS/patch-enUS.MPQ",
            "enUS/realmlist.wtf",
            "enUS/speech-enUS.MPQ",
        ])
    }

    #[test]
    fn wotlk_mount_order_is_the_reference_s() {
        let files = wotlk_install();
        assert_eq!(
            mount_order(wotlk(), &files, "enUS").unwrap(),
            owned(&[
                "enUS/lichking-speech-enUS.MPQ",
                "enUS/expansion-speech-enUS.MPQ",
                "enUS/lichking-locale-enUS.MPQ",
                "enUS/expansion-locale-enUS.MPQ",
                "enUS/speech-enUS.MPQ",
                "enUS/locale-enUS.MPQ",
                "common-2.MPQ",
                "common.MPQ",
                "lichking.MPQ",
                "expansion.MPQ",
                "enUS/patch-enUS.MPQ",
                "patch.MPQ",
                // `data\enus\…` sorts below `data\patch-…`, so the locale patches lose to these.
                "enUS/patch-enUS-2.MPQ",
                "enUS/patch-enUS-3.MPQ",
                "patch-2.MPQ",
                "patch-3.MPQ",
            ])
        );
    }

    #[test]
    fn wotlk_patch_sort_is_by_full_path_so_the_locale_name_decides() {
        // `data\rurU\…` sorts above `data\patch-…`: the reference's sort, not a locale rule.
        let files = owned(&[
            "common.MPQ",
            "patch-2.MPQ",
            "ruRU/locale-ruRU.MPQ",
            "ruRU/speech-ruRU.MPQ",
            "ruRU/patch-ruRU-2.MPQ",
        ]);
        let order = mount_order(wotlk(), &files, "ruRU").unwrap();
        assert_eq!(
            order[order.len() - 2..],
            owned(&["patch-2.MPQ", "ruRU/patch-ruRU-2.MPQ"])
        );
    }

    #[test]
    fn wotlk_fails_on_a_missing_required_archive() {
        let files: Vec<String> = wotlk_install()
            .into_iter()
            .filter(|f| f != "common.MPQ")
            .collect();
        let err = mount_order(wotlk(), &files, "enUS").unwrap_err();
        assert!(err.to_string().contains("common.MPQ"), "{err}");
    }

    #[test]
    fn wotlk_skips_a_missing_optional_archive() {
        let files: Vec<String> = wotlk_install()
            .into_iter()
            .filter(|f| f != "lichking.MPQ")
            .collect();
        let order = mount_order(wotlk(), &files, "enUS").unwrap();
        assert!(!order.iter().any(|f| f == "lichking.MPQ"));
    }

    #[test]
    fn wotlk_fails_on_alternate_mpq_rather_than_skip_it() {
        let mut files = wotlk_install();
        files.push("Alternate.MPQ".into());
        assert!(mount_order(wotlk(), &files, "enUS").is_err());
    }

    #[test]
    fn a_1_x_data_folder_is_not_a_3_3_5a_one() {
        let files = owned(&["dbc.MPQ", "patch.MPQ", "patch-2.MPQ"]);
        assert!(mount_order(wotlk(), &files, "enUS").is_err());
    }
}

#[test]
#[ignore = "requires zhCN-only 8606 data in BENILLA_TBC_LOCAL_DATA"]
fn tbc_login_locale_matches_mounted_fallback() {
    let data = std::env::var_os("BENILLA_TBC_LOCAL_DATA").unwrap();
    let path = Path::new(&data);
    for wanted in ["zhCN", "frFR", "enUS"] {
        let selected = Chain::resolve_tbc_locale(path, wanted).unwrap();
        let mounted = Chain::open_tbc(path, wanted).unwrap();
        assert_eq!(selected, "zhCN");
        assert_eq!(selected, mounted.locale().script_name());
    }
}
