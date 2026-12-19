#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use packjpg::{
    convert_verified, convert_with_details, probe_format, CodecOptions, ErrorTolerance, Format,
};

const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliConfig {
    discard_meta: bool,
    error_tolerance: ErrorTolerance,
    verify: bool,
    overwrite: bool,
    recursive: bool,
    out_dir: Option<PathBuf>,
    jobs: usize,
    verbosity: u8,
    inputs: Vec<PathBuf>,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            discard_meta: false,
            error_tolerance: ErrorTolerance::Strict,
            verify: false,
            overwrite: false,
            recursive: false,
            out_dir: None,
            jobs: 1,
            verbosity: 1,
            inputs: Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParseOutcome {
    Help,
    Version,
    Run(Box<CliConfig>),
}

#[derive(Debug)]
struct WorkItem {
    input: PathBuf,
    rel_path: PathBuf,
}

const MAX_JOBS: usize = 64;

fn auto_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, MAX_JOBS)
}

fn parse_jobs_value(raw: &str) -> Result<usize, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid thread count '{raw}'"));
    }
    let val: usize = raw
        .parse()
        .map_err(|_| format!("thread count out of range: '{raw}'"))?;
    if val > MAX_JOBS {
        return Err(format!(
            "thread count '{raw}' exceeds maximum supported value ({MAX_JOBS})"
        ));
    }
    Ok(if val == 0 { auto_parallelism() } else { val })
}

fn os_starts_with_dash(s: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes().starts_with(b"-")
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().next() == Some(u16::from(b'-'))
    }
    #[cfg(not(any(unix, windows)))]
    {
        s.to_str().is_some_and(|st| st.starts_with('-'))
    }
}

fn strip_os_prefix(s: &OsStr, prefix: &str) -> Option<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes()
            .strip_prefix(prefix.as_bytes())
            .map(|rest| OsStr::from_bytes(rest).to_os_string())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = s.encode_wide().collect();
        let pref: Vec<u16> = prefix.encode_utf16().collect();
        wide.strip_prefix(pref.as_slice())
            .map(OsString::from_wide)
    }
    #[cfg(not(any(unix, windows)))]
    {
        s.to_str()
            .and_then(|st| st.strip_prefix(prefix))
            .map(OsString::from)
    }
}

fn parse_args<I, S>(args: I) -> Result<ParseOutcome, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let raw_args: Vec<OsString> = args
        .into_iter()
        .map(|s| s.as_ref().to_os_string())
        .collect();

    let mut cfg = CliConfig::default();
    let mut after_sep = false;
    let mut i = 0usize;

    while i < raw_args.len() {
        let arg = &raw_args[i];
        if !after_sep && arg == OsStr::new("-") {
            return Err(
                "stdin ('-') is not supported (pass -- - to process a file named '-')".to_string(),
            );
        }
        if after_sep || !os_starts_with_dash(arg) {
            if arg.is_empty() {
                return Err("empty input path".to_string());
            }
            cfg.inputs.push(PathBuf::from(arg));
            i += 1;
            continue;
        }

        if let Some(dir) = strip_os_prefix(arg, "-out=") {
            if dir.is_empty() {
                return Err("output directory in -out=... must not be empty".to_string());
            }
            cfg.out_dir = Some(PathBuf::from(dir));
            i += 1;
            continue;
        }
        if let Some(dir) = strip_os_prefix(arg, "--out=") {
            if dir.is_empty() {
                return Err("output directory in --out=... must not be empty".to_string());
            }
            cfg.out_dir = Some(PathBuf::from(dir));
            i += 1;
            continue;
        }

        let Some(arg_str) = arg.to_str() else {
            return Err(format!(
                "unknown option '{}' (try --help)",
                arg.to_string_lossy()
            ));
        };

        match arg_str {
            "--" => {
                after_sep = true;
            }
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "-V" | "--version" => return Ok(ParseOutcome::Version),
            "-d" | "--discard-meta" => cfg.discard_meta = true,
            "-p" | "--permissive" => cfg.error_tolerance = ErrorTolerance::Permissive,
            "-ver" | "--verify" => cfg.verify = true,
            "-o" | "--overwrite" => cfg.overwrite = true,
            "-r" | "--recursive" => cfg.recursive = true,
            "-np" => {}
            "-q" | "--quiet" => cfg.verbosity = 0,
            "-v0" => cfg.verbosity = 0,
            "-v1" => cfg.verbosity = 1,
            "-v2" => cfg.verbosity = 2,
            "-out" | "--out" => {
                i += 1;
                let dir = raw_args
                    .get(i)
                    .ok_or_else(|| format!("missing output directory after {arg_str}"))?;
                if dir.is_empty() {
                    return Err(format!("output directory after {arg_str} must not be empty"));
                }
                cfg.out_dir = Some(PathBuf::from(dir));
            }
            "--jobs" => {
                i += 1;
                let val = raw_args
                    .get(i)
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| "missing or invalid thread count after --jobs".to_string())?;
                cfg.jobs = parse_jobs_value(val)?;
            }
            "-j" => {
                if let Some(next_os) = raw_args.get(i + 1) {
                    if let Some(next) = next_os.to_str() {
                        if !next.is_empty()
                            && next.bytes().all(|b| b.is_ascii_digit())
                            && fs::symlink_metadata(next_os).is_err()
                        {
                            cfg.jobs = parse_jobs_value(next)?;
                            i += 1;
                        } else {
                            cfg.jobs = auto_parallelism();
                        }
                    } else {
                        cfg.jobs = auto_parallelism();
                    }
                } else {
                    cfg.jobs = auto_parallelism();
                }
            }
            _ => {
                if let Some(val) = arg_str.strip_prefix("--jobs=") {
                    cfg.jobs = parse_jobs_value(val)?;
                } else if let Some(val) = arg_str.strip_prefix("-j") {
                    cfg.jobs = parse_jobs_value(val)?;
                } else {
                    return Err(format!("unknown option '{arg_str}' (try --help)"));
                }
            }
        }

        i += 1;
    }

    if cfg.inputs.is_empty() {
        return Err("no input files specified (try --help)".to_string());
    }

    Ok(ParseOutcome::Run(Box::new(cfg)))
}

fn help_text(program: &str) -> String {
    format!(
        "{ver} (packjpg-rs {PKG_VERSION})\n\
Lossless JPEG <-> PJG recompression (100% bit-identical to C++ packJPG v2.5n)\n\n\
Usage: {program} [OPTIONS] <FILES_OR_DIRS...>\n\n\
Options:\n\
  -h, --help            Show this help message\n\
  -V, --version         Print version information\n\
  -d, --discard-meta    Discard non-essential JPEG metadata\n\
  -p, --permissive      Proceed on warnings (err_tol = 2)\n\
  -ver, --verify        Verify round-trip bit-exactness before committing output\n\
  -o, --overwrite       Overwrite existing files (preserves mode; replaces symlinks)\n\
  -out, --out <dir>     Write output files into <dir> (also -out=<dir>, --out=<dir>)\n\
  -r, --recursive       Recursively process directories (.jpg/.jpeg/.pjg)\n\
  -j, -j<N>, --jobs <N> Parallel worker threads (0 or bare -j = auto, max 64, default: 1)\n\
  -v0, -v1, -v2         Verbosity level (default: 1)\n\
  -q, --quiet           Suppress progress output (same as -v0)\n\
  -np                   Compatibility no-op\n\
  --                    Treat remaining arguments as paths\n",
        ver = packjpg::VERSION,
    )
}

fn has_supported_image_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("pjg")
}

fn walk_dir_sorted(
    base: &Path,
    dir: &Path,
    excluded_out_dir: Option<&Path>,
    out: &mut Vec<WorkItem>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory '{}': {e}", dir.display()))?;
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            format!(
                "failed reading entry in '{}': {e}",
                dir.display()
            )
        })?;
        children.push(entry.path());
    }
    children.sort();

    for path in children {
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if let Some(excl) = excluded_out_dir {
                if fs::canonicalize(&path).is_ok_and(|c| c == excl) {
                    continue;
                }
            }
            walk_dir_sorted(base, &path, excluded_out_dir, out)?;
        } else if meta.is_file() && has_supported_image_ext(&path) {
            let rel = path
                .strip_prefix(base)
                .unwrap_or_else(|_| Path::new(path.file_name().unwrap_or_default()))
                .to_path_buf();
            out.push(WorkItem {
                input: path,
                rel_path: rel,
            });
        }
    }
    Ok(())
}

fn collect_work_items(
    inputs: &[PathBuf],
    recursive: bool,
    out_dir: Option<&Path>,
) -> Result<Vec<WorkItem>, String> {
    let excluded_out_dir = out_dir.map(canonical_or_normalized);
    let mut items = Vec::new();
    for path in inputs {
        let meta = fs::metadata(path)
            .map_err(|e| format!("cannot access '{}': {e}", path.display()))?;
        if meta.is_dir() {
            if !recursive {
                return Err(format!(
                    "'{}' is a directory (pass -r/--recursive to process directories)",
                    path.display()
                ));
            }
            walk_dir_sorted(path, path, excluded_out_dir.as_deref(), &mut items)?;
        } else {
            let file_name = path
                .file_name()
                .ok_or_else(|| format!("invalid file path '{}'", path.display()))?;
            items.push(WorkItem {
                input: path.clone(),
                rel_path: PathBuf::from(file_name),
            });
        }
    }
    Ok(items)
}

fn replace_or_append_ext(path: &Path, target_format: Format) -> PathBuf {
    let target_ext = match target_format {
        Format::Jpg => "pjg",
        Format::Pjg => "jpg",
        Format::Unknown => return path.to_path_buf(),
    };

    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let replace = match target_format {
        Format::Jpg => ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"),
        Format::Pjg => ext.eq_ignore_ascii_case("pjg"),
        Format::Unknown => false,
    };

    if replace {
        // Rust's Path::with_extension maps "..jpg" / "..jpeg" / "..pjg" to parent dir "..".
        if path.file_stem() == Some(OsStr::new(".")) {
            let mut name = OsString::from("..");
            name.push(target_ext);
            return match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
                _ => PathBuf::from(name),
            };
        }
        let candidate = path.with_extension(target_ext);
        if candidate.file_name().is_some() {
            return candidate;
        }
    }
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(target_ext);
    PathBuf::from(os)
}

fn resolve_output_path(item: &WorkItem, out_dir: Option<&Path>, src_format: Format) -> PathBuf {
    match out_dir {
        Some(dir) => dir.join(replace_or_append_ext(&item.rel_path, src_format)),
        None => replace_or_append_ext(&item.input, src_format),
    }
}

fn conflict_key(path: &Path) -> PathBuf {
    let norm = canonical_or_normalized(path);
    #[cfg(any(windows, target_os = "macos"))]
    {
        if let Some(s) = norm.to_str() {
            return PathBuf::from(s.to_lowercase());
        }
    }
    norm
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    conflict_key(a) == conflict_key(b)
}

fn push_normalized_component(out: &mut PathBuf, comp: std::path::Component<'_>) {
    use std::path::Component;
    match comp {
        Component::CurDir => {}
        Component::ParentDir => {
            if let Some(Component::Normal(_)) = out.components().next_back() {
                out.pop();
            } else if !matches!(
                out.components().next_back(),
                Some(Component::RootDir | Component::Prefix(_))
            ) {
                out.push(comp.as_os_str());
            }
        }
        Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
            out.push(comp.as_os_str());
        }
    }
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        push_normalized_component(&mut out, comp);
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let comps: Vec<_> = path.components().collect();
    for k in (1..=comps.len()).rev() {
        let mut prefix = PathBuf::new();
        for &c in &comps[..k] {
            prefix.push(c.as_os_str());
        }
        if let Ok(mut resolved) = fs::canonicalize(&prefix) {
            for &c in &comps[k..] {
                push_normalized_component(&mut resolved, c);
            }
            return fs::canonicalize(&resolved).unwrap_or(resolved);
        }
    }
    if path.is_relative() {
        if let Ok(mut cwd) = std::env::current_dir() {
            for c in comps {
                push_normalized_component(&mut cwd, c);
            }
            return fs::canonicalize(&cwd).unwrap_or(cwd);
        }
    }
    lexical_clean(path)
}

fn check_batch_conflicts(items: &[WorkItem], out_dir: Option<&Path>) -> Result<(), String> {
    let mut input_keys: HashMap<PathBuf, usize> = HashMap::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        input_keys.entry(conflict_key(&item.input)).or_insert(idx);
    }

    let mut seen_outputs: HashMap<PathBuf, usize> = HashMap::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        if !fs::metadata(&item.input).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let mut hdr = [0u8; 2];
        let Ok(mut f) = File::open(&item.input) else {
            continue;
        };
        if !f.metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        if f.read_exact(&mut hdr).is_err() {
            continue;
        }
        let fmt = probe_format(&hdr);
        if fmt == Format::Unknown {
            continue;
        }
        let out_path = resolve_output_path(item, out_dir, fmt);
        let out_key = conflict_key(&out_path);
        if let Some(prev_idx) = seen_outputs.insert(out_key.clone(), idx) {
            return Err(format!(
                "output collision: '{}' and '{}' both resolve to '{}'",
                items[prev_idx].input.display(),
                item.input.display(),
                out_path.display()
            ));
        }
        if let Some(&other_idx) = input_keys.get(&out_key) {
            if other_idx != idx {
                return Err(format!(
                    "input/output conflict: processing '{}' would overwrite input '{}'",
                    item.input.display(),
                    items[other_idx].input.display()
                ));
            }
        }
    }
    Ok(())
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn create_sibling_temp(target: &Path, restrictive_mode: bool) -> io::Result<(PathBuf, File)> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let raw_stem = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("packjpg_out");
    let mut end = raw_stem.len().min(64);
    while end > 0 && !raw_stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = if end == 0 {
        "packjpg_out"
    } else {
        &raw_stem[..end]
    };
    let pid = std::process::id();

    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.packjpg.{pid}.{seq}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if restrictive_mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = restrictive_mode;
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary output file",
    ))
}

fn write_stdout(text: &str) {
    let _ = io::stdout().lock().write_all(text.as_bytes());
}

fn write_stdout_line(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
}

fn write_stderr_line(line: &str) {
    let mut err = io::stderr().lock();
    let _ = writeln!(err, "{line}");
}

fn write_output_atomic(target: &Path, bytes: &[u8], overwrite: bool) -> Result<(), String> {
    // Normalize parents containing '..' without following a leaf symlink so create_dir_all
    // does not create spurious sibling directories (e.g. nonexist/../out -> out).
    let norm_target: PathBuf;
    let target = match (target.parent(), target.file_name()) {
        (Some(parent), Some(name))
            if !parent.as_os_str().is_empty()
                && parent
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir)) =>
        {
            norm_target = canonical_or_normalized(parent).join(name);
            &norm_target
        }
        _ => target,
    };

    let mut existing_perms: Option<fs::Permissions> = None;
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if !overwrite {
                return Err(format!(
                    "output '{}' already exists (pass -o to overwrite)",
                    target.display()
                ));
            }
            if !meta.is_file() && !meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to overwrite non-regular file '{}'",
                    target.display()
                ));
            }
            if meta.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    existing_perms =
                        Some(fs::Permissions::from_mode(meta.permissions().mode() & 0o777));
                }
                #[cfg(not(unix))]
                {
                    existing_perms = Some(meta.permissions());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!("failed to stat output '{}': {e}", target.display()));
        }
    }

    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create output directory '{}': {e}",
                parent.display()
            )
        })?;
    }

    let (tmp_path, mut file) = create_sibling_temp(target, existing_perms.is_some())
        .map_err(|e| format!("failed to create temp file for '{}': {e}", target.display()))?;

    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        if let Some(perms) = existing_perms.as_ref() {
            file.set_permissions(perms.clone())?;
        }
        drop(file);
        if overwrite {
            #[cfg(windows)]
            let cleared_target_ro = if existing_perms.as_ref().is_some_and(|p| p.readonly()) {
                let mut writable = existing_perms.as_ref().unwrap().clone();
                writable.set_readonly(false);
                fs::set_permissions(target, writable).is_ok()
            } else {
                false
            };
            let rename_res = fs::rename(&tmp_path, target);
            #[cfg(windows)]
            if rename_res.is_err() && cleared_target_ro {
                if let Some(perms) = existing_perms.as_ref() {
                    let _ = fs::set_permissions(target, perms.clone());
                }
            }
            rename_res?;
        } else {
            match fs::hard_link(&tmp_path, target) {
                Ok(()) => {
                    let _ = fs::remove_file(&tmp_path);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "output '{}' appeared concurrently (pass -o to overwrite)",
                            target.display()
                        ),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                    match fs::symlink_metadata(target) {
                        Ok(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                format!(
                                    "output '{}' appeared concurrently (pass -o to overwrite)",
                                    target.display()
                                ),
                            ));
                        }
                        Err(stat_err) if stat_err.kind() == io::ErrorKind::NotFound => {}
                        Err(stat_err) => return Err(stat_err),
                    }
                    fs::rename(&tmp_path, target)?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed writing '{}': {e}", target.display()));
    }

    Ok(())
}

const MAX_INPUT_BYTES: u64 = 640 * 1024 * 1024;

fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let in_meta = fs::metadata(path).map_err(|e| format!("cannot access '{}': {e}", path.display()))?;
    if !in_meta.is_file() {
        return Err(format!("refusing to read non-regular input '{}'", path.display()));
    }
    if in_meta.len() > max_bytes {
        return Err(format!(
            "refusing to read '{}': size {} exceeds maximum supported limit ({max_bytes} bytes)",
            path.display(),
            in_meta.len()
        ));
    }
    let mut file = File::open(path).map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    let open_meta = file
        .metadata()
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if !open_meta.is_file() {
        return Err(format!("refusing to read non-regular input '{}'", path.display()));
    }
    if open_meta.len() > max_bytes {
        return Err(format!(
            "refusing to read '{}': size {} exceeds maximum supported limit ({max_bytes} bytes)",
            path.display(),
            open_meta.len()
        ));
    }
    let mut buf = Vec::new();
    let cap_hint = usize::try_from(open_meta.len().min(16 * 1024 * 1024)).unwrap_or(0);
    buf.try_reserve(cap_hint)
        .map_err(|_| format!("out of memory reading '{}'", path.display()))?;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("failed to read '{}': {e}", path.display())),
        };
        let new_len = (buf.len() as u64).saturating_add(n as u64);
        if new_len > max_bytes {
            return Err(format!(
                "refusing to read '{}': file grew past maximum supported limit ({max_bytes} bytes)",
                path.display()
            ));
        }
        buf.try_reserve(n)
            .map_err(|_| format!("out of memory reading '{}'", path.display()))?;
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn process_item(item: &WorkItem, cfg: &CliConfig, io_lock: &Mutex<()>) -> Result<(), String> {
    let t0 = Instant::now();
    let input_bytes = read_regular_file_bounded(&item.input, MAX_INPUT_BYTES)?;

    let src_format = probe_format(&input_bytes);
    if src_format == Format::Unknown {
        return Err(format!(
            "'{}': filetype of input stream is unknown",
            item.input.display()
        ));
    }

    let out_path = resolve_output_path(item, cfg.out_dir.as_deref(), src_format);
    if same_path(&item.input, &out_path) {
        return Err(format!(
            "refusing to overwrite input path '{}'",
            item.input.display()
        ));
    }

    if !cfg.overwrite && fs::symlink_metadata(&out_path).is_ok() {
        return Err(format!(
            "output '{}' already exists (pass -o to overwrite)",
            out_path.display()
        ));
    }

    let opts = CodecOptions {
        discard_meta: cfg.discard_meta,
        error_tolerance: cfg.error_tolerance,
        custom_settings: None,
    };

    let details = if cfg.verify {
        convert_verified(&input_bytes, &opts)
    } else {
        convert_with_details(&input_bytes, &opts)
    }
    .map_err(|e| format!("'{}': {e}", item.input.display()))?;

    write_output_atomic(&out_path, &details.output, cfg.overwrite)?;

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if details.warning.is_some() || cfg.verbosity >= 1 {
        let _guard = io_lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(warn) = &details.warning {
            write_stderr_line(&format!("warning: '{}': {warn}", item.input.display()));
        }
        if cfg.verbosity >= 1 {
            let pct = if !input_bytes.is_empty() {
                (details.output.len() as f64 / input_bytes.len() as f64) * 100.0
            } else {
                100.0
            };
            if cfg.verbosity >= 2 {
                write_stdout_line(&format!(
                    "{} -> {} ({} B -> {} B, {pct:.2}%, {elapsed_ms:.2} ms){}",
                    item.input.display(),
                    out_path.display(),
                    input_bytes.len(),
                    details.output.len(),
                    if cfg.verify { " [verified]" } else { "" }
                ));
            } else {
                write_stdout_line(&format!(
                    "{} -> {} ({} B -> {} B, {pct:.2}%)",
                    item.input.display(),
                    out_path.display(),
                    input_bytes.len(),
                    details.output.len()
                ));
            }
        }
    }

    Ok(())
}

fn run_cli<I, S>(program: &str, args: I) -> ExitCode
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let cfg = match parse_args(args) {
        Ok(ParseOutcome::Help) => {
            write_stdout(&help_text(program));
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Version) => {
            write_stdout_line(&format!("{} (packjpg-rs {PKG_VERSION})", packjpg::VERSION));
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Run(cfg)) => cfg,
        Err(msg) => {
            write_stderr_line(&format!("error: {msg}"));
            return ExitCode::from(2);
        }
    };

    let items = match collect_work_items(&cfg.inputs, cfg.recursive, cfg.out_dir.as_deref()) {
        Ok(items) => items,
        Err(msg) => {
            write_stderr_line(&format!("error: {msg}"));
            return ExitCode::from(1);
        }
    };

    if items.is_empty() {
        write_stderr_line("error: no supported image files found");
        return ExitCode::from(1);
    }

    if let Err(msg) = check_batch_conflicts(&items, cfg.out_dir.as_deref()) {
        write_stderr_line(&format!("error: {msg}"));
        return ExitCode::from(1);
    }

    let io_lock = Mutex::new(());
    let next_idx = AtomicUsize::new(0);
    let err_count = AtomicUsize::new(0);
    let worker_count = cfg.jobs.max(1).min(items.len());

    let worker = || loop {
        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
        let Some(item) = items.get(idx) else {
            break;
        };
        if let Err(msg) = process_item(item, &cfg, &io_lock) {
            err_count.fetch_add(1, Ordering::Relaxed);
            let _guard = io_lock.lock().unwrap_or_else(|p| p.into_inner());
            write_stderr_line(&format!("error: {msg}"));
        }
    };

    if worker_count <= 1 {
        worker();
    } else {
        std::thread::scope(|scope| {
            let mut spawned = 0usize;
            while spawned + 1 < worker_count {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, worker)
                    .is_err()
                {
                    break;
                }
                spawned += 1;
            }
            worker();
        });
    }

    if err_count.load(Ordering::Relaxed) > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let mut raw = std::env::args_os();
    let program = raw
        .next()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "packjpg".to_string());
    let prog_name = Path::new(&program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("packjpg");
    run_cli(prog_name, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compat_and_modern_flags() {
        let out = parse_args(["-d", "-p", "-ver", "-o", "-r", "-out", "dest", "-j", "2", "-v2", "a.jpg"])
            .unwrap();
        let ParseOutcome::Run(cfg) = out else {
            panic!("expected Run");
        };
        assert!(cfg.discard_meta);
        assert_eq!(cfg.error_tolerance, ErrorTolerance::Permissive);
        assert!(cfg.verify);
        assert!(cfg.overwrite);
        assert!(cfg.recursive);
        assert_eq!(cfg.out_dir.as_deref(), Some(Path::new("dest")));
        assert_eq!(cfg.jobs, 2);
        assert_eq!(cfg.verbosity, 2);
        assert_eq!(cfg.inputs, vec![PathBuf::from("a.jpg")]);
    }

    #[test]
    fn parses_inline_forms_and_separator() {
        let out = parse_args([
            "--discard-meta",
            "--permissive",
            "--verify",
            "--overwrite",
            "--recursive",
            "-out=out_a",
            "-j0",
            "--quiet",
            "-np",
            "--",
            "-weird.jpg",
        ])
        .unwrap();
        let ParseOutcome::Run(cfg) = out else {
            panic!("expected Run");
        };
        assert!(cfg.discard_meta);
        assert_eq!(cfg.error_tolerance, ErrorTolerance::Permissive);
        assert!(cfg.verify);
        assert!(cfg.overwrite);
        assert!(cfg.recursive);
        assert_eq!(cfg.out_dir.as_deref(), Some(Path::new("out_a")));
        assert!(cfg.jobs >= 1);
        assert_eq!(cfg.verbosity, 0);
        assert_eq!(cfg.inputs, vec![PathBuf::from("-weird.jpg")]);
    }

    #[test]
    fn maps_extensions_case_insensitively() {
        assert_eq!(
            replace_or_append_ext(Path::new("dir/PHOTO.JPEG"), Format::Jpg),
            PathBuf::from("dir/PHOTO.pjg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new("dir/photo.pjg"), Format::Pjg),
            PathBuf::from("dir/photo.jpg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new("dir/raw.bin"), Format::Jpg),
            PathBuf::from("dir/raw.bin.pjg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new("dir/raw.dat"), Format::Pjg),
            PathBuf::from("dir/raw.dat.jpg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new("..jpg"), Format::Jpg),
            PathBuf::from("..pjg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new("dir/..jpeg"), Format::Jpg),
            PathBuf::from("dir/..pjg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new("dir/..pjg"), Format::Pjg),
            PathBuf::from("dir/..jpg")
        );
        assert_eq!(
            replace_or_append_ext(Path::new(".jpg"), Format::Jpg),
            PathBuf::from(".jpg.pjg")
        );
    }

    #[test]
    fn rejects_invalid_flags_and_missing_inputs() {
        assert!(parse_args::<[&str; 0], &str>([]).is_err());
        assert!(parse_args(["--unknown"]).is_err());
        assert!(parse_args(["-out="]).is_err());
        assert!(parse_args(["-out", ""]).is_err());
        assert!(parse_args(["--jobs", "abc", "a.jpg"]).is_err());
        assert!(parse_args(["-j65", "a.jpg"]).is_err());
        assert!(parse_args(["--jobs", "99999", "a.jpg"]).is_err());
        assert!(parse_args(["-"]).is_err());
        let Ok(ParseOutcome::Run(dash_cfg)) = parse_args(["--", "-"]) else {
            panic!("expected -- - to parse as literal filename");
        };
        assert_eq!(dash_cfg.inputs, vec![PathBuf::from("-")]);
    }

    #[test]
    fn read_regular_file_bounded_enforces_limit() {
        let dir = std::env::temp_dir().join(format!("packjpg_cli_cap_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("sample.bin");
        fs::write(&path, [1u8, 2, 3, 4, 5]).unwrap();

        assert_eq!(read_regular_file_bounded(&path, 5).unwrap(), vec![1, 2, 3, 4, 5]);
        assert!(read_regular_file_bounded(&path, 4).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
