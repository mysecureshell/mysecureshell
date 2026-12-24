// SPDX-License-Identifier: GPL-2.0-only

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Component, Path, PathBuf},
};

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat, fstat, linkat, mkdirat,
    open, openat2, readlinkat, renameat_with, statat, symlinkat, unlinkat,
};

use crate::config::{OptionName as Opt, Policy};

pub struct Filesystem {
    root: OwnedFd,
    root_path: PathBuf,
    home: PathBuf,
    virtual_root: bool,
    confined: bool,
}

impl Filesystem {
    pub fn new(policy: &Policy) -> io::Result<Self> {
        if policy.flag(Opt::CreateHome) && !policy.home.exists() {
            rustix::fs::mkdir(
                &policy.home,
                Mode::RUSR | Mode::WUSR | Mode::XUSR | Mode::RGRP | Mode::XGRP,
            )?;
        }
        let home = fs::canonicalize(&policy.home)?;
        let virtual_root = policy.flag(Opt::VirtualChroot);
        let confined = virtual_root || policy.flag(Opt::StayAtHome);
        let root_path = if confined {
            home.clone()
        } else {
            PathBuf::from("/")
        };
        let root = open(
            &root_path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(Self {
            root,
            root_path,
            home,
            virtual_root,
            confined,
        })
    }

    pub fn absolute(&self, path: &Path) -> PathBuf {
        self.root_path.join(path)
    }

    pub fn path(&self, name: &[u8], policy: &Policy) -> io::Result<PathBuf> {
        if name.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let path = Path::new(OsStr::from_bytes(name));
        let relative = if path.is_absolute() {
            let prefix = if self.virtual_root {
                Path::new("/")
            } else {
                &self.root_path
            };
            normalize(
                path.strip_prefix(prefix)
                    .map_err(|_| denied())?
                    .components(),
                self.confined && !self.virtual_root,
            )?
        } else {
            let cwd = self
                .home
                .strip_prefix(&self.root_path)
                .map_err(|_| denied())?;
            normalize(
                cwd.components().chain(path.components()),
                self.confined && !self.virtual_root,
            )?
        };
        self.check_policy(&relative, policy)?;
        Ok(relative)
    }

    fn check_policy(&self, relative: &Path, policy: &Policy) -> io::Result<()> {
        if policy.flag(Opt::IgnoreHidden)
            && relative.components().any(|part| {
                matches!(
                    part, Component::Normal(name) if name.as_bytes().starts_with(b".")
                )
            })
        {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        let absolute = self.root_path.join(relative);
        let name = relative.file_name().unwrap_or_else(|| OsStr::new("."));
        if policy.permits_path(absolute.as_os_str().as_bytes(), name.as_bytes()) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    fn canonical(&self, relative: &Path, policy: &Policy) -> io::Result<PathBuf> {
        let relative = self.resolve(relative)?;
        self.check_policy(&relative, policy)?;
        Ok(relative)
    }

    fn resolve(&self, relative: &Path) -> io::Result<PathBuf> {
        let absolute = fs::canonicalize(self.root_path.join(relative))?;
        absolute
            .strip_prefix(&self.root_path)
            .map(Path::to_path_buf)
            .map_err(|_| io::Error::from(io::ErrorKind::NotFound))
    }

    fn descriptor(&self, path: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        let name = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        openat2(
            &self.root,
            name,
            flags | OFlags::CLOEXEC,
            mode,
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(Into::into)
    }

    fn parent(&self, relative: &Path) -> io::Result<(OwnedFd, OsString)> {
        let parent = relative.parent().ok_or_else(denied)?;
        let name = relative.file_name().ok_or_else(denied)?;
        let parent = self.resolve(parent)?;
        let parent = self.descriptor(&parent, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())?;
        Ok((parent, name.to_os_string()))
    }

    pub fn open_file(
        &self,
        path: &Path,
        flags: OFlags,
        mode: Mode,
        policy: &Policy,
    ) -> io::Result<File> {
        let flags = flags | OFlags::NONBLOCK;
        let fd = if flags.contains(OFlags::CREATE | OFlags::EXCL) {
            let (parent, name) = self.parent(path)?;
            openat2(
                &parent,
                name,
                flags | OFlags::CLOEXEC,
                mode,
                ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS | ResolveFlags::BENEATH,
            )?
        } else {
            match self.canonical(path, policy) {
                Ok(canonical) => {
                    let existing = self.descriptor(&canonical, OFlags::PATH, Mode::empty())?;
                    if FileType::from_raw_mode(fstat(&existing)?.st_mode) != FileType::RegularFile {
                        return Err(denied());
                    }
                    // Reopen the already-verified inode through a descriptor owned by this
                    // process. An attacker-controlled path must never be opened for I/O
                    // before its file type is known.
                    reopen(&existing, flags & !(OFlags::CREATE | OFlags::EXCL))?
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && flags.contains(OFlags::CREATE) =>
                {
                    let (parent, name) = self.parent(path)?;
                    openat2(
                        &parent,
                        name,
                        flags | OFlags::CLOEXEC | OFlags::EXCL,
                        mode,
                        ResolveFlags::NO_SYMLINKS
                            | ResolveFlags::NO_MAGICLINKS
                            | ResolveFlags::BENEATH,
                    )?
                }
                Err(error) => return Err(error),
            }
        };
        let meta = fstat(&fd)?;
        if FileType::from_raw_mode(meta.st_mode) != FileType::RegularFile {
            return Err(denied());
        }
        Ok(File::from(fd))
    }

    pub fn open_descriptor(
        &self,
        path: &Path,
        flags: OFlags,
        policy: &Policy,
    ) -> io::Result<OwnedFd> {
        let fd = self.descriptor(&self.canonical(path, policy)?, OFlags::PATH, Mode::empty())?;
        if flags.contains(OFlags::PATH) {
            return Ok(fd);
        }
        let kind = FileType::from_raw_mode(fstat(&fd)?.st_mode);
        if !matches!(kind, FileType::RegularFile | FileType::Directory) {
            return Err(denied());
        }
        reopen(&fd, flags | OFlags::NONBLOCK)
    }

    pub fn open_directory(&self, path: &Path, policy: &Policy) -> io::Result<(Dir, PathBuf)> {
        let real = self.canonical(path, policy)?;
        let fd = self.descriptor(&real, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
        Ok((Dir::new(fd)?, real))
    }

    pub fn stat(&self, path: &Path, follow: bool, policy: &Policy) -> io::Result<Stat> {
        if follow || path.as_os_str().is_empty() {
            return Ok(fstat(self.open_descriptor(path, OFlags::PATH, policy)?)?);
        }
        let (parent, name) = self.parent(path)?;
        Ok(statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?)
    }

    pub fn visible(&self, path: &Path, policy: &Policy) -> io::Result<()> {
        self.check_policy(path, policy)?;
        if policy.flag(Opt::HideNoAccess) {
            use nix::unistd::{AccessFlags, access};
            let canonical = self.canonical(path, policy)?;
            let fd = self.descriptor(&canonical, OFlags::PATH, Mode::empty())?;
            let stable = descriptor_path(&fd);
            let allowed = [AccessFlags::R_OK, AccessFlags::W_OK, AccessFlags::X_OK]
                .iter()
                .any(|permission| access(stable.as_str(), *permission).is_ok());
            if !allowed {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
        }
        Ok(())
    }

    pub fn realpath(&self, path: &Path, policy: &Policy) -> io::Result<Vec<u8>> {
        let real = match self.canonical(path, policy) {
            Ok(real) => real,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (parent, _) = self.parent(path)?;
                drop(parent);
                path.to_owned()
            }
            Err(error) => return Err(error),
        };
        let prefix = if self.virtual_root {
            Path::new("/")
        } else {
            &self.root_path
        };
        let mut visible = prefix.join(&real).into_os_string().into_vec();
        if self
            .stat(&real, true, policy)
            .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory)
            && !visible.ends_with(b"/")
        {
            visible.push(b'/');
        }
        Ok(visible)
    }

    pub fn mkdir(&self, path: &Path, mode: Mode, policy: &Policy) -> io::Result<()> {
        self.check_policy(path, policy)?;
        let (parent, name) = self.parent(path)?;
        Ok(mkdirat(parent, name, mode)?)
    }

    pub fn remove(&self, path: &Path, directory: bool, policy: &Policy) -> io::Result<()> {
        self.check_policy(path, policy)?;
        let (parent, name) = self.parent(path)?;
        let flags = if directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        Ok(unlinkat(parent, name, flags)?)
    }

    pub fn rename(
        &self,
        old: &Path,
        new: &Path,
        overwrite: bool,
        policy: &Policy,
    ) -> io::Result<()> {
        self.check_policy(old, policy)?;
        self.check_policy(new, policy)?;
        let (from, old) = self.parent(old)?;
        let (to, new) = self.parent(new)?;
        let flags = if overwrite {
            RenameFlags::empty()
        } else {
            RenameFlags::NOREPLACE
        };
        Ok(renameat_with(from, old, to, new, flags)?)
    }

    pub fn hardlink(&self, old: &Path, new: &Path, policy: &Policy) -> io::Result<()> {
        self.check_policy(old, policy)?;
        self.check_policy(new, policy)?;
        let (from, old) = self.parent(old)?;
        let (to, new) = self.parent(new)?;
        Ok(linkat(from, old, to, new, AtFlags::empty())?)
    }

    pub fn symlink(&self, target: &[u8], link: &Path, policy: &Policy) -> io::Result<()> {
        let target_path = Path::new(OsStr::from_bytes(target));
        if target.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let target = if self.virtual_root && target_path.is_absolute() {
            let relative = self.path(target, policy)?;
            self.root_path.join(relative)
        } else {
            target_path.to_owned()
        };
        self.check_policy(link, policy)?;
        let (parent, name) = self.parent(link)?;
        Ok(symlinkat(target, parent, name)?)
    }

    pub fn readlink(&self, path: &Path, policy: &Policy) -> io::Result<Vec<u8>> {
        self.check_policy(path, policy)?;
        let (parent, name) = self.parent(path)?;
        let target = readlinkat(parent, name, Vec::new())?.into_bytes();
        let target = Path::new(OsStr::from_bytes(&target));
        if self.virtual_root && target.is_absolute() {
            let relative = target.strip_prefix(&self.root_path).map_err(|_| denied())?;
            return Ok(Path::new("/").join(relative).into_os_string().into_vec());
        }
        if self.confined && target.is_absolute() && !target.starts_with(&self.root_path) {
            return Err(denied());
        }
        Ok(target.as_os_str().as_bytes().to_vec())
    }

    pub fn listing_path(&self, parent: &Path, name: &OsStr) -> PathBuf {
        if name == "." {
            parent.to_owned()
        } else if name == ".." {
            parent.parent().unwrap_or_else(|| Path::new("")).to_owned()
        } else {
            parent.join(name)
        }
    }
}

fn descriptor_path(fd: &OwnedFd) -> String {
    format!("/proc/self/fd/{}", fd.as_raw_fd())
}

fn reopen(fd: &OwnedFd, flags: OFlags) -> io::Result<OwnedFd> {
    let descriptor = descriptor_path(fd);
    Ok(open(
        descriptor.as_str(),
        flags | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

fn normalize<'a>(
    parts: impl Iterator<Item = Component<'a>>,
    confined: bool,
) -> io::Result<PathBuf> {
    let mut path = PathBuf::new();
    for component in parts {
        match component {
            Component::Normal(name) => path.push(name),
            Component::ParentDir if !path.pop() && confined => return Err(denied()),
            Component::ParentDir | Component::CurDir => {}
            _ => return Err(denied()),
        }
    }
    Ok(path)
}

pub fn denied() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}

#[cfg(test)]
mod tests;
