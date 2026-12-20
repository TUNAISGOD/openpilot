use crate::{
    image,
    manifest::{self, Paths},
    Error, Observer,
};
use openpilot_process_supervision::CapturedCommand;
use std::{
    ffi::OsString,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Stdio,
};

pub trait Commands {
    fn abctl(&mut self, args: &[&str], merged: bool) -> Result<(bool, String), Error>;
    fn set_unbootable(&mut self, slot: u32) -> Result<(), Error> {
        manifest::slot_suffix(slot)?;
        let (success, output) = self.abctl(&["--set_unbootable", &slot.to_string()], true)?;
        // AGNOS 19.8 can exit 0 on failure. Both supported versions are silent on success.
        if !success || !output.trim().is_empty() {
            return Err(Error::Contract(format!(
                "abctl --set_unbootable {slot} failed: {}",
                output.trim()
            )));
        }
        Ok(())
    }
}
pub struct NativeCommands {
    pub launcher: PathBuf,
    pub abctl: PathBuf,
}
impl NativeCommands {
    fn command(&self, argv: Vec<OsString>) -> Result<CapturedCommand, Error> {
        Ok(CapturedCommand {
            launcher: self.launcher.clone(),
            cwd: std::env::current_dir()?,
            argv,
        })
    }
}
impl Commands for NativeCommands {
    fn abctl(&mut self, args: &[&str], merged: bool) -> Result<(bool, String), Error> {
        let mut output = tempfile::tempfile()?;
        let mut argv = vec![self.abctl.clone().into_os_string()];
        argv.extend(args.iter().map(OsString::from));
        let stderr = if merged {
            output.try_clone()?.into()
        } else {
            Stdio::inherit()
        };
        let mut child = self
            .command(argv)?
            .spawn_redirected(output.try_clone()?.into(), stderr)?;
        let status = child.process.wait()?;
        output.seek(SeekFrom::Start(0))?;
        let mut text = String::new();
        output.read_to_string(&mut text)?;
        Ok((status.success(), text))
    }
}
pub fn target_slot(commands: &mut dyn Commands) -> Result<u32, Error> {
    let (success, slot) = commands.abctl(&["--boot_slot"], true)?;
    if !success {
        return Err(Error::Contract("abctl --boot_slot failed".into()));
    }
    match slot.trim() {
        "_a" => Ok(1),
        "_b" => Ok(0),
        _ => Err(Error::Contract(format!(
            "invalid abctl --boot_slot output: {slot:?}"
        ))),
    }
}
pub fn verify(paths: &Paths, manifest: &Path, slot: u32) -> Result<bool, Error> {
    for partition in manifest::load(manifest)? {
        if !image::verify(paths, slot, &partition, false)? {
            return Ok(false);
        }
    }
    Ok(true)
}
// Resolve the boot partition via the same label used by the writer. Do not
// assume a fixed UFS LUN or derive its name by stripping decimal digits.
fn boot_disk(partitions: &Path, sys_block: &Path, label: &str) -> Result<(PathBuf, u32), Error> {
    let device = partitions.join(label).canonicalize()?;
    let invalid = || Error::Contract("cannot identify the AGNOS boot partition".into());
    let entry = sys_block
        .join(device.file_name().ok_or_else(invalid)?)
        .canonicalize()?;
    let number = std::fs::read_to_string(entry.join("partition"))?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    let disk = entry
        .parent()
        .and_then(Path::file_name)
        .ok_or_else(invalid)?;
    Ok((device.with_file_name(disk), number))
}

fn unbootable_entry(output: &str, number: u32, label: &str) -> bool {
    let mut fields = output.split_ascii_whitespace();
    let nr = fields.next().and_then(|s| s.parse::<u32>().ok());
    let name = fields.next();
    let flags = fields
        .next()
        .and_then(|s| s.strip_prefix("0x"))
        .and_then(|s| u64::from_str_radix(s, 16).ok());
    nr == Some(number) && name == Some(label)
        && fields.next() == Some("gpt") && fields.next().is_none()
        // GPT bits 48..55 hold priority, active, tries, successful and unbootable.
        && flags.is_some_and(|v| (v >> 48) & 0xff == 0x80)
}

fn verify_unbootable(paths: &Paths, slot: u32) -> Result<(), Error> {
    // Only a redirected, offline fixture can omit the device partition table.
    if paths.partitions != Paths::default().partitions && !Path::new("/AGNOS").exists() {
        return Ok(());
    }
    let label = format!("boot{}", manifest::slot_suffix(slot)?);
    let (disk, number) = boot_disk(&paths.partitions, Path::new("/sys/class/block"), &label)?;
    // 19.8 abctl can silently return 0 even when its GPT write failed. Read the
    // disk table directly, not a cached udev property. --raw only lists entries.
    let result = std::process::Command::new("/usr/bin/partx")
        .args([
            "--raw",
            "--noheadings",
            "--output",
            "NR,NAME,FLAGS,SCHEME",
            "--nr",
        ])
        .arg(number.to_string())
        .arg("--")
        .arg(&disk)
        .output()?;
    let output = String::from_utf8_lossy(&result.stdout);
    if !result.status.success() || !unbootable_entry(&output, number, &label) {
        return Err(Error::Contract(format!(
            "cannot confirm {label} is unbootable on {}: {} {}",
            disk.display(),
            output.trim(),
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(())
}

pub fn flash(
    paths: &Paths,
    manifest: &Path,
    slot: u32,
    standalone: bool,
    retry_network: bool,
    commands: &mut dyn Commands,
    observer: &mut dyn Observer,
) -> Result<(), Error> {
    let partitions = manifest::load(manifest)?;
    observer.log("info", &format!("Target slot {slot}"));
    commands.set_unbootable(slot)?;
    verify_unbootable(paths, slot)?;
    for partition in partitions {
        let mut attempt = 1;
        loop {
            match image::flash(paths, slot, &partition, standalone, observer) {
                Ok(()) => break,
                Err(Error::Request {
                    class,
                    message: _,
                    transient,
                }) => {
                    observer.log("exception", "Failed");
                    let waiting = retry_network && transient;
                    if attempt >= 5 && !waiting {
                        return Err(Error::Contract(format!("Download failed after {attempt} attempts. Check the connection or update server, then Retry.")));
                    }
                    observer.log(
                        "info",
                        &format!(
                            "Failed to download {}, retrying (attempt {attempt}): {class}",
                            partition.name
                        ),
                    );
                    observer.progress(
                        if waiting {
                            "Waiting for internet"
                        } else {
                            "Retrying download"
                        },
                        0,
                    );
                    observer.sleep(10);
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
    observer.log("info", &format!("AGNOS ready on slot {slot}"));
    Ok(())
}
pub fn swap(
    paths: &Paths,
    manifest: &Path,
    slot: u32,
    commands: &mut dyn Commands,
    observer: &mut dyn Observer,
) -> Result<(), Error> {
    for partition in manifest::load(manifest)? {
        if !partition.full_check {
            image::clear_hash(paths, slot, &partition)?;
        }
    }
    let mut last = String::new();
    for attempt in 1..=5 {
        observer.progress(&format!("Switching boot slot {attempt}/5"), 100);
        let (success, output) = commands.abctl(&["--set_active", &slot.to_string()], true)?;
        last = output;
        let lower = last.to_ascii_lowercase();
        if success
            && last.contains("lun as boot lun")
            && !lower.contains("no such file or directory")
            && !lower.contains("failed")
            && !lower.contains("error")
        {
            observer.log("info", &format!("Swap successful {last}"));
            return Ok(());
        }
        observer.log("error", &format!("Swap failed ({attempt}/5): {last}"));
        if attempt < 5 {
            observer.sleep(1);
        }
    }
    Err(Error::Contract(format!(
        "Failed to switch boot slot after 5 attempts: {}",
        last.trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Reply(bool, &'static str);
    impl Commands for Reply {
        fn abctl(&mut self, _args: &[&str], merged: bool) -> Result<(bool, String), Error> {
            assert!(merged);
            Ok((self.0, self.1.into()))
        }
    }

    struct Quiet;
    impl Observer for Quiet {
        fn log(&mut self, _: &str, _: &str) {}
        fn progress(&mut self, _: &str, _: i64) {}
        fn sleep(&mut self, _: u64) {}
    }

    #[test]
    fn only_a_known_boot_slot_selects_the_other_slot() {
        assert_eq!(target_slot(&mut Reply(true, "_a\n")).unwrap(), 1);
        assert_eq!(target_slot(&mut Reply(true, "_b\n")).unwrap(), 0);
        for data in ["", " ", "a", "_c", "_a\n_b", "error\n_a"] {
            assert!(target_slot(&mut Reply(true, data)).is_err());
        }
        assert!(target_slot(&mut Reply(false, "_b")).is_err());
    }

    #[test]
    fn reject_unbootable_errors_including_zero_exit_diagnostics() {
        for slot in [0, 1] {
            assert!(Reply(true, "").set_unbootable(slot).is_ok());
            assert!(Reply(false, "").set_unbootable(slot).is_err());
            assert!(
                Reply(true, "libabctl_setUnbootable: No such file or directory")
                    .set_unbootable(slot)
                    .is_err()
            );
        }
        assert!(Reply(true, "").set_unbootable(2).is_err());
    }

    #[test]
    fn resolves_boot_disk_from_label_and_sysfs() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let labels = root.join("dev/disk/by-partlabel");
        let sys = root.join("sys/class/block");
        let entry = root.join("devices/block/nvme1n1/nvme1n1p12");
        for dir in [&labels, &sys, &entry] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(root.join("dev/nvme1n1p12"), "").unwrap();
        symlink("../../nvme1n1p12", labels.join("boot_b")).unwrap();
        symlink(&entry, sys.join("nvme1n1p12")).unwrap();
        assert!(boot_disk(&labels, &sys, "boot_b").is_err());
        std::fs::write(entry.join("partition"), "12\n").unwrap();
        assert_eq!(
            boot_disk(&labels, &sys, "boot_b").unwrap(),
            (root.join("dev/nvme1n1"), 12)
        );
    }

    #[test]
    fn gpt_readback_rejects_silent_failure_and_wrong_slot() {
        let check = |line| unbootable_entry(line, 2, "boot_b");
        assert!(check("2 boot_b 0x80000000000000 gpt\n"));
        assert!(check("2 boot_b 0x80000000000001 gpt"));
        for line in [
            "",
            "1 boot_b 0x80000000000000 gpt",
            "2 boot_a 0x80000000000000 gpt",
            "2 boot_b 0x7f000000000000 gpt",
            "2 boot_b 0x81000000000000 gpt",
            "2 boot_b 0x80000000000000 dos",
            "2 boot_b 0x80000000000000 gpt\nextra",
        ] {
            assert!(!check(line), "{line}");
        }
    }

    #[test]
    fn swap_requires_clean_success_and_a_boot_lun_marker() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("manifest.json");
        std::fs::write(&file, "[]").unwrap();
        let paths = Paths {
            partitions: dir.path().into(),
            ..Paths::default()
        };
        let marker = "setting /dev/disk/by-partlabel/xbl_b lun as boot lun";
        assert!(swap(&paths, &file, 1, &mut Reply(true, marker), &mut Quiet).is_ok());
        for mut reply in [
            Reply(true, ""),
            Reply(false, marker),
            Reply(
                true,
                "No such file or directory\nsetting xbl_b lun as boot lun",
            ),
            Reply(
                true,
                "setting xbl_b lun as boot lun\nlibabctl_setActive: failed to update GPT",
            ),
        ] {
            assert!(swap(&paths, &file, 1, &mut reply, &mut Quiet).is_err());
        }
    }
}
