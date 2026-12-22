//! Replace a per-user Linux AppImage in its original directory.
//! The caller supplies both file records from its verified list. It must
//! authorize rollback again and confirm health before retiring the old file.
use crate::Artifact;
use rustix::fs::{
    flock, fstatvfs, mkdirat, open, openat, renameat_with, unlinkat, AtFlags, FlockOperation, Mode,
    OFlags, RenameFlags, StatVfsMountFlags,
};
use rustix::io::Errno;
use rustix::process::{geteuid, getuid};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const DIR: OFlags = OFlags::DIRECTORY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);
const PREVIOUS: &str = "previous";
const RETAINED: [&str; 3] = ["retained-1", "retained-2", "retained-3"];
const FULL: &str = "Three older copies remain. Keep a working backup and use the manual download.";

fn ensure(ok: bool, message: &'static str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn owned(file: &File, dir: bool) -> io::Result<()> {
    let m = file.metadata()?;
    ensure(
        m.uid() == geteuid().as_raw()
            && m.mode() & 0o7022 == 0
            && if dir {
                m.is_dir() && m.mode() & 0o300 == 0o300
            } else {
                m.is_file() && m.nlink() == 1 && m.mode() & 0o100 != 0
            },
        "The AppImage needs a writable folder and a single executable file owned by this user",
    )
}

fn image(dir: &File, name: &Path) -> io::Result<File> {
    let file = File::from(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    owned(&file, false)?;
    header(file)
}

/// Check the Type 2 AppImage header before any file can run. The release
/// list supplies the digest that authenticates the entire file.
fn header(mut file: File) -> io::Result<File> {
    let mut bytes = [0; 20];
    file.read_exact(&mut bytes)?;
    ensure(
        &bytes[..6] == b"\x7fELF\x02\x01"
            && &bytes[8..11] == b"AI\x02"
            && u16::from_le_bytes([bytes[18], bytes[19]]) == 62,
        "Expected an x86-64 Type 2 AppImage",
    )?;
    file.rewind()?;
    Ok(file)
}

/// Create a private partial download or resume a regular file from an older
/// client. Check the open descriptor before changing its mode or contents.
/// The caller must still authenticate the complete result before use.
pub fn open_partial(path: &Path) -> io::Result<File> {
    let file = File::from(open(
        path,
        OFlags::CREATE | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::RUSR | Mode::WUSR,
    )?);
    let m = file.metadata()?;
    ensure(
        m.is_file() && m.nlink() == 1 && m.uid() == geteuid().as_raw(),
        "Expected a single partial download owned by this user",
    )?;
    if m.mode() & 0o7777 != 0o600 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

pub fn download(path: &Path) -> io::Result<File> {
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let m = file.metadata()?;
    ensure(
        m.is_file() && m.nlink() == 1 && m.uid() == geteuid().as_raw() && m.mode() & 0o022 == 0,
        "Expected a private download",
    )?;
    header(file)
}

/// Locate the outer file. An unpacked binary or an inherited APPIMAGE
/// variable on its own is insufficient.
pub fn running(inner: &Path) -> io::Result<PathBuf> {
    let path = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("Open the installed AppImage to update it"))
    };
    let app = path("APPIMAGE")?;
    let root = path("APPDIR")?.canonicalize()?;
    let exe = std::env::current_exe()?.canonicalize()?;
    ensure(
        !inner.is_absolute()
            && !inner.as_os_str().is_empty()
            && root.parent().is_some()
            && exe.starts_with(&root)
            && exe == root.join(inner)
            && !app.starts_with(&root),
        "This program did not start in the installed AppImage",
    )?;
    Ok(app)
}

/// All name changes use descriptors for the two directories. An advisory
/// lock serializes cooperating updaters for this installation. Other code
/// running as the same user still has the user's file permissions.
pub struct AppImage {
    dir: File,
    name: OsString,
    slot: File,
}

impl Drop for AppImage {
    fn drop(&mut self) {
        // A child between fork and exec can still hold the same open file
        // description. Unlock explicitly so the next check can run at once.
        let _ = flock(&self.slot, FlockOperation::Unlock);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Saved,
    Staged,
    Superseding,
    Retry,
}

impl AppImage {
    fn location(path: &Path) -> io::Result<(File, OsString)> {
        ensure(
            !geteuid().is_root() && geteuid() == getuid(),
            "Use your regular account to update the AppImage",
        )?;
        ensure(
            path.is_absolute() && path.canonicalize()? == path,
            "Use the original AppImage path",
        )?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing AppImage folder"))?;
        let dir = File::from(open(parent, DIR, Mode::empty())?);
        owned(&dir, true)?;
        ensure(
            !fstatvfs(&dir)?
                .f_flag
                .intersects(StatVfsMountFlags::RDONLY | StatVfsMountFlags::NOEXEC),
            "The AppImage needs a writable folder that allows programs to run",
        )?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("Missing AppImage name"))?
            .to_owned();
        Ok((dir, name))
    }

    /// Read the running file without creating staging files.
    pub fn inspect(path: &Path) -> io::Result<File> {
        let (dir, name) = Self::location(path)?;
        image(&dir, name.as_ref())
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let (dir, name) = Self::location(path)?;
        image(&dir, name.as_ref())?;
        let folder = format!(".6529-update-{:x}", Sha256::digest(name.as_encoded_bytes()));
        match mkdirat(&dir, &folder, Mode::RWXU) {
            Ok(()) => dir.sync_all()?,
            Err(Errno::EXIST) => (),
            Err(e) => return Err(e.into()),
        }
        let slot = File::from(openat(&dir, &folder, DIR, Mode::empty())?);
        owned(&slot, true)?;
        ensure(
            slot.metadata()?.mode() & 0o077 == 0,
            "The update folder must be private",
        )?;
        flock(&slot, FlockOperation::NonBlockingLockExclusive)?;
        let app = Self { dir, name, slot };
        app.resume()?;
        Ok(app)
    }

    fn current(&self, record: Artifact<'_>) -> io::Result<()> {
        ensure(
            record.matches(image(&self.dir, self.name.as_ref())?)?,
            "The installed AppImage differs from the release list",
        )
    }

    fn saved(&self, name: &str, record: Artifact<'_>) -> io::Result<()> {
        ensure(
            record.matches(image(&self.slot, name.as_ref())?)?,
            "The saved AppImage differs from the release list",
        )
    }

    /// A slot left by any previous run must be checked before reuse.
    pub fn occupied(&self) -> io::Result<bool> {
        match rustix::fs::statat(&self.slot, PREVIOUS, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn can_restore(&self, current: Artifact<'_>, previous: Artifact<'_>) -> bool {
        self.current(current).is_ok() && self.saved(PREVIOUS, previous).is_ok()
    }

    fn sync(&self) -> io::Result<()> {
        self.dir.sync_all()?;
        self.slot.sync_all()
    }

    // While superseding B, keep its rollback file A at "previous". Swap
    // the new candidate C directly with B in a separate slot. A crash
    // leaves either the original pair intact or B here for promotion.
    fn recovery_names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.slot)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if name.starts_with("exchange-") || RETAINED.contains(&name) {
                names.push(name.to_owned());
                ensure(names.len() <= RETAINED.len() + 1, FULL)?;
            }
        }
        Ok(names)
    }

    fn resume(&self) -> io::Result<()> {
        let mut pending = self.recovery_names()?;
        pending.retain(|n| n.starts_with("exchange-"));
        if pending.is_empty() {
            return Ok(());
        }
        let (_, live) = crate::measure(image(&self.dir, self.name.as_ref())?)?;
        let mut found = None;
        for name in pending {
            let Some((before, after)) = name["exchange-".len()..].split_once('-') else {
                continue;
            };
            // The name records intent only. Match both actual files. Running
            // or retiring either still requires the caller's verified records.
            if before != after
                && live == after
                && crate::measure(image(&self.slot, name.as_ref())?)?.1 == before
            {
                ensure(
                    found.is_none(),
                    "More than one possible AppImage recovery file",
                )?;
                found = Some(name);
            }
        }
        if let Some(name) = found {
            self.promote(&name)?;
        }
        Ok(())
    }

    fn promote(&self, name: &str) -> io::Result<()> {
        if self.occupied()? {
            self.retain_previous()?;
        }
        self.move_slot(name, PREVIOUS)
    }

    // Never run or silently discard an unrelated saved file. A new release
    // can supersede an unhealthy one. Leave the older generation available
    // for manual recovery, with a hard bound on total retained copies.
    fn retain_previous(&self) -> io::Result<()> {
        for name in RETAINED {
            match renameat_with(
                &self.slot,
                PREVIOUS,
                &self.slot,
                name,
                RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return self.slot.sync_all(),
                Err(Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::other(FULL))
    }

    fn exchange(
        &self,
        before: Artifact<'_>,
        after: Artifact<'_>,
        permitted: impl FnOnce() -> bool,
        source: Source,
    ) -> io::Result<()> {
        ensure(
            before != after,
            "The release list names the same file twice",
        )?;
        self.current(before)?;
        let pending = format!("exchange-{}-{}", before.sha256, after.sha256);
        let replacing = matches!(source, Source::Superseding | Source::Retry);
        let other = if replacing {
            pending.as_str()
        } else {
            PREVIOUS
        };
        let checked = if source == Source::Superseding {
            "incoming"
        } else {
            other
        };
        self.saved(checked, after)?;
        let swap = || {
            renameat_with(
                &self.dir,
                &self.name,
                &self.slot,
                other,
                RenameFlags::EXCHANGE,
            )
        };
        if !permitted() {
            // Only discard a file we staged on this attempt. A reused
            // candidate may have been the previous recovery copy.
            if source == Source::Staged {
                self.confirm(before, after)?;
            }
            return Err(io::Error::other("The application paused the update"));
        }
        if source == Source::Superseding {
            self.move_slot("incoming", other)?;
        }
        if let Err(e) = swap() {
            if source == Source::Superseding {
                // This new copy never ran. Leave earlier retries alone.
                self.current(before)?;
                self.saved(other, after)?;
                self.move_slot(other, "incoming")?;
            }
            return Err(e.into());
        }
        let verify = || {
            self.sync()
                .and_then(|_| self.current(after))
                .and_then(|_| self.saved(other, before))
        };
        if let Err(e) = verify() {
            // Undo only our exchange. Never delete either copy after a failed check.
            swap()?;
            self.sync()?;
            self.current(before)?;
            self.saved(other, after)?;
            return Err(e);
        }
        if replacing {
            // Both names were checked and synced. A promotion interrupted
            // here is resumed on open, without running the exchange again.
            // Reporting an install failure would discard the application's
            // probation record even though the new image is already live.
            let _ = self.promote(other);
        }
        Ok(())
    }

    fn move_slot(&self, from: &str, to: &str) -> io::Result<()> {
        renameat_with(&self.slot, from, &self.slot, to, RenameFlags::NOREPLACE)?;
        self.slot.sync_all()
    }

    /// Stage on the same filesystem. If a process stopped just before the
    /// exchange, reuse only a complete copy of this exact candidate.
    pub fn install(
        &self,
        source: &Path,
        before: Artifact<'_>,
        after: Artifact<'_>,
    ) -> io::Result<()> {
        self.install_if(source, before, after, || true)
    }

    /// The application can withdraw permission just before the exchange,
    /// after staging and checking both files. A later retry must match them.
    pub fn install_if(
        &self,
        source: &Path,
        before: Artifact<'_>,
        after: Artifact<'_>,
        permitted: impl FnOnce() -> bool,
    ) -> io::Result<()> {
        self.current(before)?;
        ensure(
            before != after,
            "The release list names the same file twice",
        )?;
        let superseded = self.occupied()?;
        if superseded && after.matches(image(&self.slot, PREVIOUS.as_ref())?)? {
            return self.exchange(before, after, permitted, Source::Saved);
        }
        if superseded {
            let pending = format!("exchange-{}-{}", before.sha256, after.sha256);
            let saved = self.recovery_names()?;
            ensure(saved.len() <= RETAINED.len(), FULL)?;
            if saved.contains(&pending) {
                return self.exchange(before, after, permitted, Source::Retry);
            }
            // A pending exchange also counts against the retention limit.
            ensure(saved.len() < RETAINED.len(), FULL)?;
        }
        let source = download(source)?;
        // This scratch name can be a partial write from an interrupted attempt.
        // Under the exclusive lock discard it without following any links.
        let temp = "incoming";
        match unlinkat(&self.slot, temp, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => (),
            Err(e) => return Err(e.into()),
        }
        let target = File::from(openat(
            &self.slot,
            temp,
            OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )?);
        let staged = (|| -> io::Result<()> {
            ensure(
                after.stage(source, &target)?,
                "The new AppImage differs from the release list",
            )?;
            target.set_permissions(std::fs::Permissions::from_mode(0o700))?;
            target.sync_all()?;
            drop(target);
            let source = if superseded {
                Source::Superseding
            } else {
                self.move_slot("incoming", PREVIOUS)?;
                Source::Staged
            };
            self.exchange(before, after, permitted, source)
        })();
        if let Err(e) = staged {
            let _ = unlinkat(&self.slot, temp, AtFlags::empty());
            return Err(e);
        }
        Ok(())
    }

    /// The caller checks current rollback policy first. A failed exchange
    /// leaves both copies on disk.
    pub fn restore(&self, current: Artifact<'_>, previous: Artifact<'_>) -> io::Result<()> {
        if self.can_restore(previous, current) {
            return self.sync();
        }
        self.exchange(current, previous, || true, Source::Saved)
    }

    /// Call only when the selected release has passed the product's checks.
    pub fn confirm(&self, current: Artifact<'_>, previous: Artifact<'_>) -> io::Result<()> {
        self.current(current)?;
        if !self.occupied()? {
            return self.slot.sync_all();
        }
        self.saved(PREVIOUS, previous)?;
        unlinkat(&self.slot, PREVIOUS, AtFlags::empty())?;
        self.slot.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releasing_the_lock_does_not_wait_for_an_inherited_descriptor() {
        let path = std::env::temp_dir().join(format!("appimage-lock-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let slot = File::open(&path).unwrap();
        flock(&slot, FlockOperation::NonBlockingLockExclusive).unwrap();
        let inherited = slot.try_clone().unwrap();
        let lock = AppImage {
            dir: File::open(&path).unwrap(),
            name: "example".into(),
            slot,
        };
        let next = File::open(&path).unwrap();
        assert!(flock(&next, FlockOperation::NonBlockingLockExclusive).is_err());
        drop(lock);
        flock(&next, FlockOperation::NonBlockingLockExclusive).unwrap();
        drop(inherited);
        std::fs::remove_dir(path).unwrap();
    }
}
