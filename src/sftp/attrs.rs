// SPDX-License-Identifier: GPL-2.0-only

use std::{io, os::fd::AsFd};

use nix::unistd::{Gid, Group, Uid, User};
use rustix::fs::{FileType, Stat};

use super::wire::{Packet, Reply, malformed};

const SIZE: u32 = 0x01;
const IDS: u32 = 0x02;
const PERMISSIONS: u32 = 0x04;
const ATIME: u32 = 0x08;
const CTIME: u32 = 0x10;
const MTIME: u32 = 0x20;
const ACL: u32 = 0x40;
const OWNER_GROUP: u32 = 0x80;
const SUBSECONDS: u32 = 0x100;
const BITS: u32 = 0x200;
const EXTENDED: u32 = 0x8000_0000;

#[derive(Default)]
pub struct Changes {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub atime: Option<(u64, u32)>,
    pub mtime: Option<(u64, u32)>,
    pub only_times_and_mode: bool,
}

impl Changes {
    pub fn parse(packet: &mut Packet<'_>, version: u32) -> io::Result<Self> {
        let flags = packet.u32()?;
        let known = if version == 3 {
            SIZE | IDS | PERMISSIONS | ATIME | EXTENDED
        } else {
            SIZE | PERMISSIONS
                | ATIME
                | CTIME
                | MTIME
                | ACL
                | OWNER_GROUP
                | SUBSECONDS
                | BITS
                | EXTENDED
        };
        if flags & !known != 0 {
            return Err(malformed());
        }
        let mut changes = Self {
            only_times_and_mode: flags & (IDS | OWNER_GROUP | ACL | EXTENDED | BITS) == 0,
            ..Self::default()
        };
        if version > 3 {
            packet.byte()?;
        }
        if flags & SIZE != 0 {
            changes.size = Some(packet.u64()?);
        }
        if version == 3 && flags & IDS != 0 {
            packet.u32()?;
            packet.u32()?;
        }
        if flags & OWNER_GROUP != 0 {
            packet.string(256)?;
            packet.string(256)?;
        }
        if flags & PERMISSIONS != 0 {
            changes.mode = Some(packet.u32()?);
        }
        if version > 3 {
            let precision = flags & SUBSECONDS != 0;
            if flags & ATIME != 0 {
                changes.atime = Some(timestamp(packet, precision)?);
            }
            if flags & CTIME != 0 {
                timestamp(packet, precision)?;
            }
            if flags & MTIME != 0 {
                changes.mtime = Some(timestamp(packet, precision)?);
            }
        } else if flags & ATIME != 0 {
            changes.atime = Some((packet.u32()?.into(), 0));
            changes.mtime = Some((packet.u32()?.into(), 0));
        }
        if flags & ACL != 0 {
            packet.string(65536)?;
        }
        if flags & BITS != 0 {
            packet.u32()?;
        }
        if flags & EXTENDED != 0 {
            let count = packet.u32()?;
            if count > 64 {
                return Err(malformed());
            }
            for _ in 0..count {
                packet.string(1024)?;
                packet.string(65536)?;
            }
        }
        Ok(changes)
    }
}

fn timestamp(packet: &mut Packet<'_>, precision: bool) -> io::Result<(u64, u32)> {
    let seconds = packet.u64()?;
    let nanos = if precision { packet.u32()? } else { 0 };
    if nanos >= 1_000_000_000 {
        return Err(malformed());
    }
    Ok((seconds, nanos))
}

pub fn empty(reply: &mut Reply, version: u32) {
    reply.u32(0);
    if version > 3 {
        reply.byte(5);
    }
}

pub fn encode(
    out: &mut Reply,
    stat: &Stat,
    version: u32,
    requested: Option<u32>,
    name: &[u8],
    acl: Option<&[u8]>,
) -> io::Result<()> {
    let available = if version == 3 {
        SIZE | IDS | PERMISSIONS | ATIME
    } else {
        SIZE | PERMISSIONS
            | OWNER_GROUP
            | ATIME
            | CTIME
            | MTIME
            | if version >= 5 { BITS } else { 0 }
            | if acl.is_some() { ACL } else { 0 }
    };
    let flags = available & requested.unwrap_or(available);
    out.u32(flags);
    if version > 3 {
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => 1,
            FileType::Directory => 2,
            FileType::Symlink => 3,
            FileType::Socket if version >= 5 => 6,
            FileType::CharacterDevice if version >= 5 => 7,
            FileType::BlockDevice if version >= 5 => 8,
            FileType::Fifo if version >= 5 => 9,
            _ => 4,
        };
        out.byte(kind);
    }
    if flags & SIZE != 0 {
        out.u64(u64::try_from(stat.st_size).unwrap_or_default());
    }
    if flags & IDS != 0 {
        out.u32(stat.st_uid);
        out.u32(stat.st_gid);
    }
    if flags & OWNER_GROUP != 0 {
        out.string(user_name(stat.st_uid).as_bytes())?;
        out.string(group_name(stat.st_gid).as_bytes())?;
    }
    if flags & PERMISSIONS != 0 {
        out.u32(stat.st_mode);
    }
    if version == 3 {
        if flags & ATIME != 0 {
            out.u32(u32::try_from(stat.st_atime).unwrap_or_default());
            out.u32(u32::try_from(stat.st_mtime).unwrap_or_default());
        }
    } else {
        for (flag, timestamp) in [
            (ATIME, stat.st_atime),
            (CTIME, stat.st_ctime),
            (MTIME, stat.st_mtime),
        ] {
            if flags & flag != 0 {
                out.u64(u64::try_from(timestamp).unwrap_or_default());
            }
        }
    }
    if flags & ACL != 0 {
        out.string(acl.unwrap_or_default())?;
    }
    if flags & BITS != 0 {
        out.u32(if name.starts_with(b".") && name != b"." && name != b".." {
            4
        } else {
            0
        });
    }
    Ok(())
}

pub fn wants_acl(requested: Option<u32>) -> bool {
    requested.is_some_and(|flags| flags & ACL != 0)
}

pub fn user_name(uid: u32) -> String {
    User::from_uid(Uid::from_raw(uid))
        .ok()
        .flatten()
        .map_or_else(|| uid.to_string(), |user| user.name)
}

pub fn group_name(gid: u32) -> String {
    Group::from_gid(Gid::from_raw(gid))
        .ok()
        .flatten()
        .map_or_else(|| gid.to_string(), |group| group.name)
}

pub fn read_acl(fd: impl AsFd, stat: &Stat) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0_u8; 8192];
    let actual = match rustix::fs::fgetxattr(fd, "system.posix_acl_access", buffer.as_mut_slice()) {
        Ok(actual) => actual,
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => {
            let mut acl = Reply::default();
            acl.u32(3);
            for (shift, who) in [(6, b"USER".as_slice()), (3, b"GROUP"), (0, b"OTHER")] {
                encode_ace(&mut acl, (stat.st_mode >> shift) & 7, who)?;
            }
            return Ok(acl.payload().to_vec());
        }
        Err(error) => return Err(error.into()),
    };
    let (entries, tail) = buffer
        .get(4..actual)
        .ok_or_else(malformed)?
        .as_chunks::<8>();
    if !tail.is_empty() {
        return Err(malformed());
    }
    let mut aces = Vec::new();
    let mut mask = 7;
    for [tag, _, perm, _, a, b, c, d] in entries {
        let id = u32::from_le_bytes([*a, *b, *c, *d]);
        let name = match *tag {
            1 => "USER".to_owned(),
            2 => user_name(id),
            4 => "GROUP".to_owned(),
            8 => group_name(id),
            16 => {
                mask = *perm;
                continue;
            }
            32 => "OTHER".to_owned(),
            _ => return Err(malformed()),
        };
        aces.push((*tag, *perm, name));
    }
    let mut acl = Reply::default();
    acl.u32(u32::try_from(aces.len()).map_err(|_| malformed())?);
    for (tag, mut mode, who) in aces {
        if matches!(tag, 2 | 4 | 8) {
            mode &= mask;
        }
        encode_ace(&mut acl, mode.into(), who.as_bytes())?;
    }
    Ok(acl.payload().to_vec())
}

fn encode_ace(out: &mut Reply, mode: u32, who: &[u8]) -> io::Result<()> {
    out.u32(0);
    out.u32(0);
    let mask = ((mode & 4) >> 2) | (mode & 2) | ((mode & 1) << 5);
    out.u32(mask);
    out.string(who)
}

#[cfg(test)]
mod tests;
