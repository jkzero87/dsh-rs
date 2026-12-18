//! Workspace instructions (AGENTS.md), loaded as dsh's agent-instructions
//! package loads them (piece 8 step 14).
//!
//! Discovery, limits, dedup, rendering, and message position follow
//! `packages/context/agent-instructions` of the dsh reference:
//!
//! - the user-global file of the harness home (`$DSH_HOME` or `~/.dsh`) and of
//!   the shared agents root (`$DSH_AGENTS_HOME` or `~/.agents`), one dedup
//!   group between them,
//! - then the candidate files (`AGENTS.md`, `CLAUDE.md`, then the `.local`
//!   overlay) of every directory from the project root — the first ancestor of
//!   the cwd holding a `.git` marker, or the cwd itself — down to the cwd,
//!   broadest first, base candidates before the local overlay in one directory,
//! - a file larger than the per-file source cap is ignored, and a file whose
//!   trimmed content duplicates an earlier file of the same group collapses,
//! - each chain (user-global, project) renders under its own byte budget,
//!   omitting the broadest files and truncating the last file to fit,
//! - the rendered baseline is one user message folded right after the claimed
//!   batch: dsh's driver appends the runtime context after it.
//!
//! dsh-rs runs one deployment: the rendering budget is dsh's 65536 bytes per
//! chain, the per-file source cap is dsh's default 1 MiB, there are no
//! additional writable roots, no subagent identity, and no instruction
//! reloading after the session starts.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Per-chain rendering budget of one dsh deployment (its snapshots set 65536).
pub const MAX_BYTES: usize = 65_536;
/// Per-file source cap: a file larger than this is ignored (dsh default).
pub const MAX_SOURCE_BYTES: usize = 1_048_576;

/// The candidate files of one directory, base before the local overlay (dsh
/// config defaults).
const BASE_CANDIDATES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const LOCAL_CANDIDATES: [&str; 2] = ["AGENTS.local.md", "CLAUDE.local.md"];
/// The root marker: the first ancestor of the cwd holding `.git` is the
/// project root (dsh config default).
const ROOT_MARKER: &str = ".git";
/// The user-global file name of both user-global roots.
const USER_GLOBAL_FILE: &str = "AGENTS.md";

/// The intro of a baseline frame (dsh AGENT_INSTRUCTIONS_INTRO).
const INTRO: &str = "The following workspace instructions may be relevant to your work. Use them as guidance when applicable. More specific instructions take precedence over broader ones. They do not override system, developer, or direct user instructions.";
/// The intro of a chain truncated to fit the budget (dsh COMPACT intro).
const COMPACT_INTRO: &str =
    "Workspace instructions were omitted or truncated to fit the configured byte budget.";

const OPEN: &str = "<system-reminder>";
const CLOSE: &str = "</system-reminder>";

/// One instruction file: the model-facing path and its content.
#[derive(Clone)]
struct LoadedFile {
    display: String,
    content: String,
    user_global: bool,
}

/// One truncation record of the budget marker.
#[derive(Clone)]
struct Truncated {
    display: String,
    original_bytes: usize,
    included_bytes: usize,
}

/// One rendered chain: the framed text plus the budget records it carries.
struct RenderedChain {
    text: String,
    omitted: Vec<String>,
    truncated: Vec<Truncated>,
    /// The sections that produced the text, in load order; empty for the
    /// frameless fallbacks.
    sections: Vec<LoadedFile>,
    /// The intro the text carries, or None for the frameless fallbacks.
    intro: Option<String>,
}

/// A discovered candidate: absolute path, display path, probed size, chain.
struct DiscoveredFile {
    path: PathBuf,
    display: String,
    size: Option<u64>,
    user_global: bool,
}

/// Discover, read, dedup, and render the baseline instruction chain; None
/// when nothing loads (no file present, every file over the source cap, or
/// every file a duplicate). An Err is only the root-marker probe failing with
/// a non-missing error, which dsh also propagates.
pub fn load_baseline(cwd: &Path) -> Result<Option<String>, String> {
    load_baseline_with(
        cwd,
        &resolve_dsh_home(),
        &resolve_agents_home(),
        MAX_BYTES,
        MAX_SOURCE_BYTES,
    )
}

/// The baseline with explicit homes and limits, so a test never reads the
/// real user data.
pub fn load_baseline_with(
    cwd: &Path,
    dsh_home: &Path,
    agents_home: &Path,
    max_bytes: usize,
    max_source_bytes: usize,
) -> Result<Option<String>, String> {
    // A disabled budget loads nothing (dsh: maxBytes <= 0 disables rendering).
    if max_bytes == 0 || max_source_bytes == 0 {
        return Ok(None);
    }
    let discovered = discover(cwd, dsh_home, agents_home)?;
    let mut loaded: Vec<LoadedFile> = Vec::new();
    for file in discovered {
        if let Some(content) = read_bounded(&file.path, file.size, max_source_bytes) {
            loaded.push(LoadedFile {
                display: file.display,
                content,
                user_global: file.user_global,
            });
        }
    }
    let kept = dedup(loaded);
    if kept.is_empty() {
        return Ok(None);
    }
    Ok(Some(render_instruction_chains(&kept, max_bytes, INTRO).text))
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// The discovery order of dsh: the two user-global files, then the candidate
/// files of every directory from the project root down to the cwd, base
/// candidates before the local overlay in each directory. A path already seen
/// is not added twice (dsh dedups by absolute path).
fn discover(
    cwd: &Path,
    dsh_home: &Path,
    agents_home: &Path,
) -> Result<Vec<DiscoveredFile>, String> {
    let cwd = normalize(cwd.to_path_buf());
    let mut files: Vec<DiscoveredFile> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    // The user-global files: harness home first, then the shared agents root.
    let user_globals = [
        (
            dsh_home.join(USER_GLOBAL_FILE),
            format!(
                "{}/{}",
                home_display(dsh_home, ".dsh", "DSH_HOME"),
                USER_GLOBAL_FILE
            ),
        ),
        (
            agents_home.join(USER_GLOBAL_FILE),
            format!(
                "{}/{}",
                home_display(agents_home, ".agents", "DSH_AGENTS_HOME"),
                USER_GLOBAL_FILE
            ),
        ),
    ];
    for (path, display) in user_globals {
        if let Some(size) = probe(&path) && seen.insert(path.clone()) {
            files.push(DiscoveredFile {
                path,
                display,
                size: Some(size),
                user_global: true,
            });
        }
    }

    // The project chain: the first ancestor holding the root marker (or the
    // cwd itself), then every directory from the root down to the cwd.
    let root = find_project_root(&cwd)?;
    for dir in ancestor_chain(&root, &cwd) {
        for candidates in [BASE_CANDIDATES.as_slice(), LOCAL_CANDIDATES.as_slice()] {
            for candidate in candidates {
                let path = dir.join(candidate);
                if let Some(size) = probe(&path) && seen.insert(path.clone()) {
                    let display = relative_display(&root, &path);
                    files.push(DiscoveredFile {
                        path,
                        display,
                        size: Some(size),
                        user_global: false,
                    });
                }
            }
        }
    }
    Ok(files)
}

/// stat follows a final-component symlink (dsh: a link to a regular file
/// loads; a broken link is absent). A regular file gives its size; anything
/// else — missing, a directory, a broken link — is skipped, which covers both
/// of dsh's absent and unavailable probe kinds for candidates.
fn probe(path: &Path) -> Option<u64> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        _ => None,
    }
}

/// The first ancestor of the cwd holding the root marker, or the cwd itself
/// (dsh's findProjectRoot). A marker probe that fails with anything but a
/// missing path is an error dsh also propagates.
fn find_project_root(cwd: &Path) -> Result<PathBuf, String> {
    let mut current = cwd.to_path_buf();
    loop {
        let marker = current.join(ROOT_MARKER);
        match fs::metadata(&marker) {
            // A marker of any type counts (a worktree `.git` file included).
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "probing the project root marker {}: {error}",
                    marker.display()
                ))
            }
        }
        let parent = match current.parent() {
            Some(parent) => parent.to_path_buf(),
            None => current.clone(),
        };
        if parent == current {
            return Ok(cwd.to_path_buf());
        }
        current = parent;
    }
}

/// The directories from the root down to the cwd, inclusive, broadest first
/// (dsh's ancestorChain).
fn ancestor_chain(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut current = cwd.to_path_buf();
    while current != root {
        chain.push(current.clone());
        let parent = match current.parent() {
            Some(parent) => parent.to_path_buf(),
            None => current.clone(),
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    chain.push(root.to_path_buf());
    chain.reverse();
    chain
}

/// The display path of a project file: root-relative with POSIX separators,
/// escaped with a leading `.` when its first component would read as a
/// user-global scope or as an absolute path (dsh escapeProjectDisplayPath).
fn relative_display(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    let first = match text.find('/') {
        Some(index) => &text[..index],
        None => &text,
    };
    let collides = first.is_empty()
        || first == "user-global"
        || first == "agents-global"
        || (first.len() == 2
            && first.ends_with(':')
            && first.as_bytes()[0].is_ascii_alphabetic());
    if collides {
        format!("./{text}")
    } else {
        text
    }
}

// ---------------------------------------------------------------------------
// Homes
// ---------------------------------------------------------------------------

/// The harness home: a non-blank `DSH_HOME` overrides `~/.dsh` (dsh
/// home-paths).
fn resolve_dsh_home() -> PathBuf {
    resolve_root(std::env::var("DSH_HOME").ok(), ".dsh")
}

/// The shared agents root: a non-blank `DSH_AGENTS_HOME` overrides
/// `~/.agents`.
fn resolve_agents_home() -> PathBuf {
    resolve_root(std::env::var("DSH_AGENTS_HOME").ok(), ".agents")
}

/// dsh's `resolve(expandHomePath(selected))`: a non-blank environment value,
/// else the default under the OS home, expanded and made absolute.
fn resolve_root(env_value: Option<String>, default_dir: &str) -> PathBuf {
    let selected = match env_value {
        Some(value) if !value.trim().is_empty() => expand_home(&value),
        _ => std::env::home_dir()
            .map(|home| home.join(default_dir))
            .unwrap_or_else(|| PathBuf::from(default_dir)),
    };
    normalize(selected)
}

/// dsh's expandHomePath: `~` and `~/...` (or `~\...`) expand to the OS home.
fn expand_home(value: &str) -> PathBuf {
    match value.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') => {
            let home = std::env::home_dir().unwrap_or_default();
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(value),
    }
}

/// Lexical resolve: make absolute against the cwd, then drop `.` and collapse
/// `..` (dsh's path.resolve; it does not require the path to exist).
fn normalize(path: PathBuf) -> PathBuf {
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut result = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    if result.as_os_str().is_empty() {
        result.push("/");
    }
    result
}

/// The model-facing home label: the default label when the resolved root is
/// the default, else the environment name (dsh rootDisplay).
fn home_display(resolved: &Path, default_dir: &str, env_name: &str) -> String {
    let default = std::env::home_dir().map(|home| normalize(home.join(default_dir)));
    match default {
        Some(default) if default == resolved => format!("~/{default_dir}"),
        _ => format!("${env_name}"),
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// Read one file under the source cap: the probed size over the cap skips it
/// before reading, the stream stops over the cap, and any read failure (a
/// file that disappeared or became unreadable) skips it, as dsh does. Node
/// decodes UTF-8 with replacement, so invalid bytes become U+FFFD here too.
fn read_bounded(path: &Path, size: Option<u64>, max_source_bytes: usize) -> Option<String> {
    if size.is_some_and(|size| size > max_source_bytes as u64) {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf).ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..read]);
        if bytes.len() > max_source_bytes {
            return None;
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Drop later files whose trimmed content duplicates an earlier file of the
/// same group (dsh dedupInstructionFilesByCandidateGroup; the SHA-1 digest is
/// replaced by a direct trimmed-content comparison, same behavior). The
/// user-global files form one group; each project directory is its own group.
fn dedup(files: Vec<LoadedFile>) -> Vec<LoadedFile> {
    let mut kept: Vec<LoadedFile> = Vec::new();
    let mut by_group: HashMap<String, Vec<String>> = HashMap::new();
    for file in files {
        let group = if file.user_global {
            "user-global".to_string()
        } else {
            scope_directory(&file.display).to_string()
        };
        let trimmed = file.content.trim().to_string();
        let digests = by_group.entry(group).or_default();
        if digests.contains(&trimmed) {
            continue;
        }
        digests.push(trimmed);
        kept.push(file);
    }
    kept
}

/// The dedup group of a project file: its display directory, `.` at the
/// project root (dsh scopeForDisplayPath on the display path).
fn scope_directory(display: &str) -> &str {
    match display.rfind('/') {
        Some(index) => &display[..index],
        None => ".",
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Render the user-global chain and the project chain under one `max_bytes`
/// each (dsh renderInstructionChains). Files from only one chain, or files
/// that fit together, render under the single budget; otherwise each chain
/// renders alone and one frame merges the records, keeping the loaded order
/// (user-global files first in a baseline). A merged frame longer than twice
/// the budget is replaced by the single-budget rendering.
fn render_instruction_chains(files: &[LoadedFile], max_bytes: usize, intro: &str) -> RenderedChain {
    let whole = render_instruction_context(files, max_bytes, intro);
    let user_global: Vec<LoadedFile> = files
        .iter()
        .filter(|file| file.user_global)
        .cloned()
        .collect();
    let project: Vec<LoadedFile> = files
        .iter()
        .filter(|file| !file.user_global)
        .cloned()
        .collect();
    if user_global.is_empty()
        || project.is_empty()
        || (whole.omitted.is_empty() && whole.truncated.is_empty())
    {
        return whole;
    }

    let chains = [
        render_instruction_context(&user_global, max_bytes, intro),
        render_instruction_context(&project, max_bytes, intro),
    ];
    // The chain whose last file loads first lists its truncation first: the
    // user-global chain when its last file precedes the project's last.
    let user_global_last = files.iter().rposition(|file| file.user_global);
    let project_last = files.iter().rposition(|file| !file.user_global);
    let chain_order = match (user_global_last, project_last) {
        (Some(user), Some(project)) if user < project => [0usize, 1],
        _ => [1, 0],
    };

    // Merged records and sections keep the loaded order: dsh maps each record
    // by display path back onto the loaded files and takes them in load order.
    let mut omitted: Vec<String> = Vec::new();
    let mut sections: Vec<LoadedFile> = Vec::new();
    for chain in &chains {
        for display in &chain.omitted {
            if !omitted.contains(display) {
                omitted.push(display.clone());
            }
        }
        for section in &chain.sections {
            if !sections.iter().any(|existing| existing.display == section.display) {
                sections.push(section.clone());
            }
        }
    }
    let load_position = |display: &str| -> usize {
        files
            .iter()
            .position(|file| file.display == display)
            .unwrap_or(usize::MAX)
    };
    omitted.sort_by_key(|display| load_position(display));
    sections.sort_by_key(|section| load_position(&section.display));
    let mut truncated: Vec<Truncated> = Vec::new();
    for chain_index in chain_order {
        truncated.extend(chains[chain_index].truncated.iter().cloned());
    }

    let intros: Vec<String> = chains
        .iter()
        .filter_map(|chain| chain.intro.clone())
        .collect();
    // A chain that kept the full frame decides the intro; otherwise the first
    // surviving (compact) intro applies; otherwise there is none.
    let merged_intro = if intros.iter().any(|value| value == intro) {
        intro.to_string()
    } else {
        intros.first().cloned().unwrap_or_default()
    };
    let text = build_instruction_text(
        &sections,
        max_bytes,
        &omitted,
        &truncated,
        Some(&merged_intro),
    );
    // Each chain text fits max_bytes; the merged frame exceeds 2 * max_bytes
    // only by the join beside a frameless chain or by a chain marker cut to
    // fit, and the single-budget rendering then replaces it.
    if text.len() > 2 * max_bytes {
        return whole;
    }
    RenderedChain {
        text,
        omitted,
        truncated,
        sections,
        intro: Some(merged_intro),
    }
}

/// Render one chain under `max_bytes` (dsh renderInstructionContext): the
/// full frame when it fits; else omit the broadest files from the front until
/// a suffix fits; else truncate the most specific (last) file to fit, first
/// with the full intro, then with the compact one; else fall back to the
/// frameless compact notice, the notice with an empty heading, and the bare
/// (possibly cut) marker.
fn render_instruction_context(
    files: &[LoadedFile],
    max_bytes: usize,
    intro: &str,
) -> RenderedChain {
    let full = build_instruction_text(files, max_bytes, &[], &[], Some(intro));
    if full.len() <= max_bytes {
        return RenderedChain {
            text: full,
            omitted: Vec::new(),
            truncated: Vec::new(),
            sections: files.to_vec(),
            intro: Some(intro.to_string()),
        };
    }

    // Omit the broadest files from the front until a suffix fits.
    for start in 1..files.len() {
        let omitted: Vec<String> = files[..start]
            .iter()
            .map(|file| file.display.clone())
            .collect();
        let text = build_instruction_text(&files[start..], max_bytes, &omitted, &[], Some(intro));
        if text.len() <= max_bytes {
            return RenderedChain {
                text,
                omitted,
                truncated: Vec::new(),
                sections: files[start..].to_vec(),
                intro: Some(intro.to_string()),
            };
        }
    }

    // Truncate the most specific file to fit.
    let most_specific = match files.last() {
        Some(file) => file,
        None => {
            return RenderedChain {
                text: String::new(),
                omitted: Vec::new(),
                truncated: Vec::new(),
                sections: Vec::new(),
                intro: None,
            }
        }
    };
    let omitted: Vec<String> = files[..files.len() - 1]
        .iter()
        .map(|file| file.display.clone())
        .collect();
    let original_bytes = most_specific.content.len();

    for candidate_intro in [intro, COMPACT_INTRO] {
        let truncated_file = truncate_to_fit(most_specific, max_bytes, &omitted, candidate_intro);
        let included_bytes = truncated_file.content.len();
        let truncated = vec![Truncated {
            display: most_specific.display.clone(),
            original_bytes,
            included_bytes,
        }];
        let text = build_instruction_text(
            std::slice::from_ref(&truncated_file),
            max_bytes,
            &omitted,
            &truncated,
            Some(candidate_intro),
        );
        if text.len() <= max_bytes {
            return RenderedChain {
                text,
                omitted,
                truncated,
                sections: vec![truncated_file],
                intro: Some(candidate_intro.to_string()),
            };
        }
    }

    // Frameless fallbacks: the compact notice, then the notice with an empty
    // heading, then the bare marker.
    let truncated = vec![Truncated {
        display: most_specific.display.clone(),
        original_bytes,
        included_bytes: 0,
    }];
    let compact_notice = escape_frame_body(&marker_text(max_bytes, &omitted, &truncated));
    let heading = LoadedFile {
        display: most_specific.display.clone(),
        content: String::new(),
        user_global: most_specific.user_global,
    };
    let compact_with_heading =
        escape_frame_body(&[compact_notice.clone(), section_text(&heading)].join("\n\n"));
    if compact_with_heading.len() <= max_bytes {
        return RenderedChain {
            text: compact_with_heading,
            omitted,
            truncated,
            sections: vec![heading],
            intro: None,
        };
    }
    let text = if compact_notice.len() <= max_bytes {
        compact_notice
    } else {
        truncate_utf8(&compact_notice, max_bytes).to_string()
    };
    RenderedChain {
        text,
        omitted,
        truncated,
        sections: Vec::new(),
        intro: None,
    }
}

/// The budget marker (dsh markerText), or the empty string when nothing was
/// omitted or truncated.
fn marker_text(max_bytes: usize, omitted: &[String], truncated: &[Truncated]) -> String {
    if omitted.is_empty() && truncated.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    if !omitted.is_empty() {
        parts.push(format!("omitted {}", omitted.join(", ")));
    }
    if !truncated.is_empty() {
        let items: Vec<String> = truncated
            .iter()
            .map(|item| {
                format!(
                    "{} from {} to {} bytes",
                    item.display, item.original_bytes, item.included_bytes
                )
            })
            .collect();
        parts.push(format!("truncated {}", items.join(", ")));
    }
    format!(
        "Workspace instruction budget {max_bytes} bytes: {}",
        parts.join("; ")
    )
}

/// One framed instruction text (dsh buildInstructionText): the marker, the
/// intro, and the sections, non-empty blocks joined by blank lines, escaped,
/// inside the system-reminder frame.
fn build_instruction_text(
    files: &[LoadedFile],
    max_bytes: usize,
    omitted: &[String],
    truncated: &[Truncated],
    intro: Option<&str>,
) -> String {
    let marker = marker_text(max_bytes, omitted, truncated);
    let mut blocks: Vec<String> = Vec::new();
    if !marker.is_empty() {
        blocks.push(marker);
    }
    if let Some(intro) = intro.filter(|intro| !intro.is_empty()) {
        blocks.push(intro.to_string());
    }
    for file in files {
        blocks.push(section_text(file));
    }
    let body = blocks.join("\n\n");
    format!("{OPEN}\n{}\n{CLOSE}", escape_frame_body(&body))
}

/// One section (dsh sectionText; no hosts, so the path is the display path).
fn section_text(file: &LoadedFile) -> String {
    format!("Instructions from: {}\n\n{}", file.display, file.content)
}

/// The largest prefix of `file.content` whose rendered text fits `max_bytes`
/// (dsh truncateToFit: binary search over the included byte count).
fn truncate_to_fit(
    file: &LoadedFile,
    max_bytes: usize,
    omitted: &[String],
    intro: &str,
) -> LoadedFile {
    let original_bytes = file.content.len();
    let mut low: isize = 0;
    let mut high: isize = original_bytes as isize;
    let mut best = truncate_utf8(&file.content, 0).to_string();
    while low <= high {
        let mid = (low + high) / 2;
        let candidate = truncate_utf8(&file.content, mid as usize);
        let truncated = vec![Truncated {
            display: file.display.clone(),
            original_bytes,
            included_bytes: candidate.len(),
        }];
        let candidate_file = LoadedFile {
            display: file.display.clone(),
            content: candidate.to_string(),
            user_global: file.user_global,
        };
        let text = build_instruction_text(
            &[candidate_file],
            max_bytes,
            omitted,
            &truncated,
            Some(intro),
        );
        if text.len() <= max_bytes {
            best = candidate.to_string();
            low = mid + 1;
        } else {
            high = mid - 1;
        }
    }
    LoadedFile {
        display: file.display.clone(),
        content: best,
        user_global: file.user_global,
    }
}

/// Cut a string to at most `max_bytes` on a code point boundary: if the first
/// excluded byte is a UTF-8 continuation byte, back up to its lead byte and
/// exclude it too (dsh truncateUtf8).
fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && (bytes[end] & 0xc0) == 0x80 {
        end -= 1;
    }
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

/// Escape a literal closing tag inside a frame body (dsh
/// escapeInstructionFrameBody): `<\/system-reminder>`.
fn escape_frame_body(body: &str) -> String {
    body.replace(CLOSE, "<\\/system-reminder>")
}
