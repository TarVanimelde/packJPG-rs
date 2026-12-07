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
