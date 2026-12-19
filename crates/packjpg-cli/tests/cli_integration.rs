use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_packjpg")
}

fn minimal_grayscale_jpeg() -> Vec<u8> {
    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    jpg.extend(std::iter::repeat_n(16u8, 64));
    jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x1F, 0x00,
        0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xC4, 0x00, 0x14, 0x10,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x1F, 0xFF, 0xD9,
    ]);
    jpg
}

struct TempDir(PathBuf);

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "packjpg_cli_test_{tag}_{}_{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn help_and_version_succeed_and_invalid_flag_exits_2() {
    let help = Command::new(bin_path()).arg("--help").output().unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("--discard-meta"));
    assert!(stdout.contains("--verify"));

    let ver = Command::new(bin_path()).arg("--version").output().unwrap();
    assert!(ver.status.success());
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.contains("packJPG v2.5n"));

    let bad = Command::new(bin_path()).arg("--not-a-flag").output().unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn roundtrip_overwrite_verify_and_discard_meta() {
    let tmp = TempDir::new("rt");
    let jpg_bytes = minimal_grayscale_jpeg();
    let jpg_path = tmp.path().join("sample.jpg");
    let pjg_path = tmp.path().join("sample.pjg");
    fs::write(&jpg_path, &jpg_bytes).unwrap();

    // Compress with -ver
    let out = Command::new(bin_path())
        .args(["-ver", "-v2"])
        .arg(&jpg_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "compress stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(pjg_path.is_file());

    // Refuse to overwrite existing sample.pjg unless -o is set
    let refuse = Command::new(bin_path()).arg(&jpg_path).output().unwrap();
    assert_eq!(refuse.status.code(), Some(1));

    // Overwrite succeeds with -o
    let overwrite = Command::new(bin_path())
        .args(["-o"])
        .arg(&jpg_path)
        .output()
        .unwrap();
    assert!(overwrite.status.success());

    // Remove original JPG, decompress back to sample.jpg with -ver, check bit-identical
    fs::remove_file(&jpg_path).unwrap();
    let decomp = Command::new(bin_path())
        .args(["-ver", "-q"])
        .arg(&pjg_path)
        .output()
        .unwrap();
    assert!(decomp.status.success());
    assert_eq!(fs::read(&jpg_path).unwrap(), jpg_bytes);

    // Discard-meta flag works cleanly
    let mut with_com = vec![0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x06, b't', b'e', b's', b't'];
    with_com.extend_from_slice(&jpg_bytes[2..]);
    let com_jpg = tmp.path().join("with_com.jpg");
    let com_pjg = tmp.path().join("with_com.pjg");
    fs::write(&com_jpg, &with_com).unwrap();

    let dm = Command::new(bin_path())
        .args(["-d", "-o"])
        .arg(&com_jpg)
        .output()
        .unwrap();
    assert!(dm.status.success());
    let dm_pjg = fs::read(&com_pjg).unwrap();
    assert!(dm_pjg.len() < fs::read(&pjg_path).unwrap().len() + 20);
}

#[test]
fn recursive_out_dir_parallel_batch_and_invalid_leaves_no_temp() {
    let tmp = TempDir::new("batch");
    let in_root = tmp.path().join("in_tree");
    let nested = in_root.join("sub/deep");
    let out_root = tmp.path().join("out_tree");
    fs::create_dir_all(&nested).unwrap();

    let jpg = minimal_grayscale_jpeg();
    fs::write(in_root.join("top.jpg"), &jpg).unwrap();
    fs::write(nested.join("leaf.jpeg"), &jpg).unwrap();

    let batch = Command::new(bin_path())
        .args(["-r", "-j", "2", "-ver", "-out"])
        .arg(&out_root)
        .arg(&in_root)
        .output()
        .unwrap();
    assert!(
        batch.status.success(),
        "batch stderr: {}",
        String::from_utf8_lossy(&batch.stderr)
    );

    let out_top = out_root.join("top.pjg");
    let out_leaf = out_root.join("sub/deep/leaf.pjg");
    assert!(out_top.is_file());
    assert!(out_leaf.is_file());
    assert_eq!(fs::read(&out_top).unwrap(), fs::read(&out_leaf).unwrap());

    // Invalid input exits 1 and leaves zero temp files
    let bad_path = tmp.path().join("broken.jpg");
    fs::write(&bad_path, b"not a jpeg").unwrap();
    let bad = Command::new(bin_path()).arg(&bad_path).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(!tmp.path().join("broken.pjg").exists());
    for entry in fs::read_dir(tmp.path()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp"), "stray temp file left behind: {name}");
    }
}

#[test]
fn verify_works_with_discard_meta_and_custom_settings_pjg() {
    let tmp = TempDir::new("ver_dm_custom");
    let jpg = minimal_grayscale_jpeg();
    let mut with_com = vec![0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x08, b'h', b'e', b'l', b'l', b'o', b'!'];
    with_com.extend_from_slice(&jpg[2..]);

    let com_jpg = tmp.path().join("meta.jpg");
    let com_pjg = tmp.path().join("meta.pjg");
    fs::write(&com_jpg, &with_com).unwrap();

    // -d -ver compressing JPG -> PJG
    let out_c = Command::new(bin_path())
        .args(["-d", "-ver"])
        .arg(&com_jpg)
        .output()
        .unwrap();
    assert!(
        out_c.status.success(),
        "-d -ver compress failed: {}",
        String::from_utf8_lossy(&out_c.stderr)
    );
    assert!(com_pjg.is_file());

    // -d -ver decompressing a metadata-bearing PJG -> stripped JPG
    let full_pjg = packjpg::compress(&with_com, &packjpg::CodecOptions::default()).unwrap();
    let full_pjg_path = tmp.path().join("full.pjg");
    let full_jpg_path = tmp.path().join("full.jpg");
    fs::write(&full_pjg_path, &full_pjg).unwrap();
    let out_d = Command::new(bin_path())
        .args(["-d", "-ver"])
        .arg(&full_pjg_path)
        .output()
        .unwrap();
    assert!(
        out_d.status.success(),
        "-d -ver decompress failed: {}",
        String::from_utf8_lossy(&out_d.stderr)
    );
    assert_eq!(fs::read(&full_jpg_path).unwrap(), jpg);

    // Custom-settings PJG with -ver
    let custom_opts = packjpg::CodecOptions {
        custom_settings: Some(packjpg::CustomSettings {
            nois_trs: [7, 2, 10, 0],
            segm_cnt: [1, 17, 49, 10],
        }),
        ..packjpg::CodecOptions::default()
    };
    let custom_pjg = packjpg::compress(&jpg, &custom_opts).unwrap();
    let custom_pjg_path = tmp.path().join("custom.pjg");
    let custom_jpg_path = tmp.path().join("custom.jpg");
    fs::write(&custom_pjg_path, &custom_pjg).unwrap();
    let out_cust = Command::new(bin_path())
        .args(["-ver", "-q"])
        .arg(&custom_pjg_path)
        .output()
        .unwrap();
    assert!(
        out_cust.status.success(),
        "custom -ver decompress failed: {}",
        String::from_utf8_lossy(&out_cust.stderr)
    );
    assert_eq!(fs::read(&custom_jpg_path).unwrap(), jpg);
}

#[test]
fn recursive_excludes_nested_out_and_rejects_collisions_and_long_names() {
    let tmp = TempDir::new("collisions");
    let jpg = minimal_grayscale_jpeg();

    // 1. Nested -out directory is skipped cleanly on repeat -r invocation
    let photos = tmp.path().join("photos");
    let packed = photos.join("packed");
    fs::create_dir_all(&photos).unwrap();
    fs::write(photos.join("one.jpg"), &jpg).unwrap();

    assert!(Command::new(bin_path())
        .args(["-r", "-out"])
        .arg(&packed)
        .arg(&photos)
        .output()
        .unwrap()
        .status
        .success());
    assert!(packed.join("one.pjg").is_file());

    // Second run must skip packed/ rather than creating packed/packed/one.jpg
    let second = Command::new(bin_path())
        .args(["-r", "-o", "-out"])
        .arg(&packed)
        .arg(&photos)
        .output()
        .unwrap();
    assert!(second.status.success());
    assert!(!packed.join("packed").exists());

    // 2. Colliding outputs under -out fail cleanly before overwriting either input
    let dir_a = tmp.path().join("a");
    let dir_b = tmp.path().join("b");
    let out_coll = tmp.path().join("coll_out");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_a.join("same.jpg"), &jpg).unwrap();
    fs::write(dir_b.join("same.jpg"), &jpg).unwrap();
    let coll = Command::new(bin_path())
        .args(["-j2", "-o", "-out"])
        .arg(&out_coll)
        .arg(dir_a.join("same.jpg"))
        .arg(dir_b.join("same.jpg"))
        .output()
        .unwrap();
    assert_eq!(coll.status.code(), Some(1));
    assert!(!out_coll.exists());

    // 3. Input/output conflict: coexist p.jpg & p.pjg with -r -o does not clobber p.pjg
    let mix = tmp.path().join("mix");
    fs::create_dir_all(&mix).unwrap();
    let pjg = packjpg::compress(&jpg, &packjpg::CodecOptions::default()).unwrap();
    fs::write(mix.join("p.jpg"), &jpg).unwrap();
    fs::write(mix.join("p.pjg"), &pjg).unwrap();
    let conflict = Command::new(bin_path())
        .args(["-r", "-o"])
        .arg(&mix)
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(1));
    assert_eq!(fs::read(mix.join("p.pjg")).unwrap(), pjg);

    // 4. Long filename near NAME_MAX (240 chars) + max -j (64) without panic; >64 rejected
    let long_name = format!("{}.jpg", "a".repeat(235));
    let long_path = tmp.path().join(&long_name);
    fs::write(&long_path, &jpg).unwrap();
    let over_cap = Command::new(bin_path())
        .args(["-j", "256"])
        .arg(&long_path)
        .output()
        .unwrap();
    assert_eq!(over_cap.status.code(), Some(2));
    let long_out = Command::new(bin_path())
        .args(["-j", "64"])
        .arg(&long_path)
        .output()
        .unwrap();
    assert!(
        long_out.status.success(),
        "long filename failed: {}",
        String::from_utf8_lossy(&long_out.stderr)
    );
    let expected_pjg = tmp.path().join(format!("{}.pjg", "a".repeat(235)));
    assert!(expected_pjg.is_file());
}

#[cfg(unix)]
#[test]
fn unix_symlinks_non_utf8_and_numeric_dir_under_j() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("unix_edge");
    let jpg = minimal_grayscale_jpeg();

    // 1. Cyclic + dangling symlinks inside -r directory are skipped safely
    let tree = tmp.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("valid.jpg"), &jpg).unwrap();
    symlink("/nonexistent/target/nowhere", tree.join("dangling.jpg")).unwrap();
    symlink(".", tree.join("self_loop")).unwrap();

    let sym_run = Command::new(bin_path())
        .args(["-r"])
        .arg(&tree)
        .output()
        .unwrap();
    assert!(
        sym_run.status.success(),
        "symlink dir run failed: {}",
        String::from_utf8_lossy(&sym_run.stderr)
    );
    assert!(tree.join("valid.pjg").is_file());

    // 2. Non-UTF-8 input filename converts cleanly
    let non_utf8_name = OsStr::from_bytes(b"caf\xff.jpg");
    let non_utf8_path = tmp.path().join(non_utf8_name);
    let non_utf8_pjg = tmp.path().join(OsStr::from_bytes(b"caf\xff.pjg"));
    fs::write(&non_utf8_path, &jpg).unwrap();
    let nu_run = Command::new(bin_path()).arg(&non_utf8_path).output().unwrap();
    assert!(
        nu_run.status.success(),
        "non-UTF-8 path failed: {}",
        String::from_utf8_lossy(&nu_run.stderr)
    );
    assert_eq!(
        fs::read(&non_utf8_pjg).unwrap(),
        packjpg::compress(&jpg, &packjpg::CodecOptions::default()).unwrap()
    );

    // 3. Bare -j followed by an existing numeric directory converts the directory cleanly
    let num_dir = tmp.path().join("2024");
    fs::create_dir_all(&num_dir).unwrap();
    fs::write(num_dir.join("pic.jpg"), &jpg).unwrap();
    let num_run = Command::new(bin_path())
        .current_dir(tmp.path())
        .args(["-r", "-j", "2024"])
        .output()
        .unwrap();
    assert!(
        num_run.status.success(),
        "numeric dir after -j failed: {}",
        String::from_utf8_lossy(&num_run.stderr)
    );
    assert!(num_dir.join("pic.pjg").is_file());
}

#[cfg(unix)]
#[test]
fn overwrite_preserves_mode_quiet_prints_warnings_and_refuses_fifos() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("cli_audit_fixes");
    let jpg = minimal_grayscale_jpeg();

    // 1. -o preserves existing regular file permissions (0600)
    let in_jpg = tmp.path().join("mode.jpg");
    let out_pjg = tmp.path().join("mode.pjg");
    fs::write(&in_jpg, &jpg).unwrap();
    fs::write(&out_pjg, b"old").unwrap();
    fs::set_permissions(&out_pjg, fs::Permissions::from_mode(0o600)).unwrap();

    let mode_run = Command::new(bin_path())
        .args(["-np", "-o"])
        .arg(&in_jpg)
        .output()
        .unwrap();
    assert!(
        mode_run.status.success(),
        "overwrite failed: {}",
        String::from_utf8_lossy(&mode_run.stderr)
    );
    let actual_mode = fs::metadata(&out_pjg).unwrap().permissions().mode() & 0o777;
    assert_eq!(actual_mode, 0o600, "expected mode 0600 preserved on -o");

    // 2. -p -q / -v0 still emits warnings to stderr
    let mut quirky = vec![0xFF, 0xD8, 0xFF, 0xF0, 0x00, 0x03, 0x41];
    quirky.extend_from_slice(&jpg[2..]);
    let q_jpg = tmp.path().join("quirky.jpg");
    fs::write(&q_jpg, &quirky).unwrap();
    let q_run = Command::new(bin_path())
        .args(["-np", "-p", "-q", "-o"])
        .arg(&q_jpg)
        .output()
        .unwrap();
    assert!(q_run.status.success());
    let q_stderr = String::from_utf8_lossy(&q_run.stderr);
    assert!(
        q_stderr.contains("warning:"),
        "expected warning on stderr even under -q, got: {q_stderr:?}"
    );
    assert!(q_run.stdout.is_empty(), "expected no stdout progress under -q");

    // 3. FIFO input and FIFO overwrite target are rejected immediately without hanging
    let fifo_in = tmp.path().join("in.jpg");
    let mk_in = Command::new("mkfifo").arg(&fifo_in).status();
    if mk_in.is_ok_and(|s| s.success()) {
        let fin_run = Command::new(bin_path()).arg(&fifo_in).output().unwrap();
        assert!(!fin_run.status.success());
        assert!(String::from_utf8_lossy(&fin_run.stderr).contains("non-regular"));

        let target_in = tmp.path().join("fifo_out_src.jpg");
        let target_fifo = tmp.path().join("fifo_out_src.pjg");
        fs::write(&target_in, &jpg).unwrap();
        assert!(Command::new("mkfifo").arg(&target_fifo).status().unwrap().success());
        let fout_run = Command::new(bin_path())
            .args(["-o"])
            .arg(&target_in)
            .output()
            .unwrap();
        assert!(!fout_run.status.success());
        assert!(String::from_utf8_lossy(&fout_run.stderr).contains("non-regular"));
    }
}

#[test]
fn nonexist_dotdot_conflict_and_same_path_rejected() {
    let tmp = TempDir::new("dotdot_conflict");
    let jpg = minimal_grayscale_jpeg();
    let in_dir = tmp.path().join("in1");
    fs::create_dir_all(&in_dir).unwrap();
    let a_jpg = in_dir.join("a.jpg");
    let a_pjg = in_dir.join("a.pjg");
    fs::write(&a_jpg, &jpg).unwrap();
    let sentinel = b"JS\x19\x00\x00\x00";
    fs::write(&a_pjg, sentinel).unwrap();

    let tricky_out = tmp.path().join("nonexist").join("..").join("in1");
    let run = Command::new(bin_path())
        .args(["-o", "-out"])
        .arg(&tricky_out)
        .arg(&a_jpg)
        .arg(&a_pjg)
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("conflict"),
        "expected input/output conflict, got: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(!tmp.path().join("nonexist").exists());
    assert_eq!(fs::read(&a_pjg).unwrap(), sentinel);

    // Single-file same-path overwrite via nonexist/.. and symlink is also refused
    #[cfg(unix)]
    {
        let s_jpg = in_dir.join("s.jpg");
        let s_pjg = in_dir.join("s.pjg");
        fs::write(&s_jpg, &jpg).unwrap();
        std::os::unix::fs::symlink(&s_jpg, &s_pjg).unwrap();
        let single = Command::new(bin_path())
            .args(["-o", "-out"])
            .arg(&tricky_out)
            .arg(&s_jpg)
            .output()
            .unwrap();
        assert_eq!(single.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&single.stderr).contains("refusing to overwrite input"));
        assert!(!tmp.path().join("nonexist").exists());
        assert!(fs::symlink_metadata(&s_pjg).unwrap().file_type().is_symlink());
    }
}
