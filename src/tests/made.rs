// SPDX-License-Identifier: BUSL-1.1
//! A Linux computer that is made up: its `/sys` and `/proc` are files in a folder, and its disks are divided and formatted by the
//! tools that people use.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{MIB, listed};
use crate::testing::MadeUp;
use crate::{Disk, Has, Holds, NotListed, Part, Server, Space, Table, Use};

pub(super) struct Computer(tempfile::TempDir);

/// Runs a tool, whatever comes of it.
pub(super) fn tool(tool: &str, with: &[&str]) -> std::process::Output {
    let path = format!(
        "{}:/usr/sbin:/sbin",
        std::env::var("PATH").unwrap_or_default()
    );
    let ran = Command::new(tool)
        .args(with)
        .env("PATH", path)
        .stdin(Stdio::null())
        .output();
    ran.unwrap_or_else(|error| panic!("{tool}: {error}"))
}

/// Runs a tool, with `input`.
pub(super) fn run(tool: &str, with: &[&str], input: &str) {
    // The system tools aren't on every user's path.
    let path = format!(
        "{}:/usr/sbin:/sbin",
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(tool);
    let command = command.args(with).env("PATH", path).stdin(Stdio::piped());
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{tool}: {error}"));
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(input.as_bytes())
        .expect("written");
    let output = child.wait_with_output().expect("run");
    assert!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Computer {
    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }

    pub(super) fn new() -> Self {
        let made = Self(tempfile::tempdir().expect("a folder"));
        for folder in ["sys/block", "proc/self", "dev"] {
            fs::create_dir_all(made.0.path().join(folder)).expect("made");
        }
        made
    }

    pub(super) fn put(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.0.path().join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("made");
        fs::write(path, text).expect("written");
    }

    /// Plugs in a disk of so many MiB, on the way `device` to it, and gives where its bytes are.
    pub(super) fn disk(&self, name: &str, mib: u64, device: &str) -> PathBuf {
        let at = self.0.path().join("sys/devices").join(device);
        fs::create_dir_all(&at).expect("made");
        self.put(
            &format!("sys/block/{name}/size"),
            format!("{}\n", mib * MIB / 512),
        );
        symlink(at, self.0.path().join(format!("sys/block/{name}/device"))).expect("linked");
        let bytes = self.0.path().join("dev").join(name);
        File::create(&bytes)
            .expect("made")
            .set_len(mib * MIB)
            .expect("made");
        bytes
    }

    /// The kernel's own idea of a part.
    pub(super) fn part(&self, disk: &str, name: &str, start: u64, numbers: &str) {
        let at = format!("sys/block/{disk}/{name}");
        self.put(&format!("{at}/partition"), "1\n");
        self.put(&format!("{at}/start"), format!("{}\n", start / 512));
        self.put(&format!("{at}/dev"), format!("{numbers}\n"));
    }

    async fn list(&self) -> Result<Vec<Disk>, NotListed> {
        listed(&Server::of(MadeUp::at(self.0.path()))).await
    }

    pub(super) async fn only(&self) -> Disk {
        let mut disks = self.list().await.expect("listed");
        assert_eq!(disks.len(), 1, "{disks:?}");
        disks.remove(0)
    }
}

pub(super) fn text(path: &Path) -> &str {
    path.to_str().expect("text")
}

/// Has a tool make a filesystem of `mib`, and writes it to a disk from `at` on.
pub(super) fn fill(disk: &Path, at: u64, mib: u64, tool: &str, with: &[&str]) {
    let made = tempfile::NamedTempFile::new().expect("a file");
    made.as_file().set_len(mib * MIB).expect("made");
    run(tool, &[with, &[text(made.path())]].concat(), "");
    let mut bytes = Vec::new();
    File::open(made.path())
        .expect("opened")
        .read_to_end(&mut bytes)
        .expect("read");
    write(disk, at, &bytes);
}

pub(super) fn write(disk: &Path, at: u64, bytes: &[u8]) {
    let mut disk = File::options().write(true).open(disk).expect("opened");
    disk.seek(SeekFrom::Start(at)).expect("there");
    disk.write_all(bytes).expect("written");
}

pub(super) fn parts(disk: &Disk) -> (Table, Vec<&Part>, Vec<(u64, u64)>) {
    let Has::Parts(table, spaces) = &disk.has else {
        panic!("{disk:?}")
    };
    let parts = spaces.iter().filter_map(|space| match space {
        Space::Part(part) => Some(part),
        Space::Free { .. } => None,
    });
    let free = spaces.iter().filter_map(|space| match space {
        Space::Free { start, length } => Some((start / MIB, length / MIB)),
        Space::Part(_) => None,
    });
    (*table, parts.collect(), free.collect())
}

fn holds(kind: &str, name: &str) -> Holds {
    Holds::Filesystem {
        kind: kind.to_owned(),
        name: name.to_owned(),
        used: None,
        asleep: Some(false),
    }
}

/// A disk as a computer with Windows and Linux has it.
const LAYOUT: &str = "label: gpt\n\
    start=2048, size=81920, type=U, name=\"EFI system partition\"\n\
    start=83968, size=40960, type=E3C9E316-0B5C-4DB8-817D-F92DF00215AE, name=\"Größe\"\n\
    start=206848, size=65536, type=L\n\
    start=165888, size=40960, type=S\n";

fn divided(computer: &Computer) -> PathBuf {
    let disk = computer.disk("nvme0n1", 200, "pci0000:00/0000:00:01.0/nvme/nvme0");
    run("sfdisk", &["-q", text(&disk)], LAYOUT);
    fill(&disk, MIB, 40, "mkfs.fat", &["-F", "32", "-n", "SYSTEM"]);
    fill(
        &disk,
        41 * MIB,
        20,
        "mkntfs",
        &["-F", "-Q", "-q", "-L", "Windows"],
    );
    fill(
        &disk,
        101 * MIB,
        32,
        "mke2fs",
        &["-q", "-t", "ext4", "-L", "root"],
    );
    fill(&disk, 81 * MIB, 20, "mkswap", &[]);
    disk
}

#[tokio::test]
async fn a_disk_is_listed_with_its_parts_what_is_on_them_and_the_space_between() {
    let computer = Computer::new();
    divided(&computer);
    computer.put(
        "sys/devices/pci0000:00/0000:00:01.0/nvme/nvme0/model",
        "Samsung SSD 980      \n",
    );
    computer.put(
        "sys/devices/pci0000:00/0000:00:01.0/nvme/nvme0/serial",
        " S64DNL0T \n",
    );
    let disk = computer.only().await;
    assert_eq!(
        (
            disk.name.as_str(),
            disk.model.as_str(),
            disk.serial.as_str()
        ),
        ("nvme0n1", "Samsung SSD 980", "S64DNL0T")
    );
    assert_eq!(
        (disk.attached.as_str(), disk.length, disk.sector),
        ("nvme", 200 * MIB, 512)
    );
    assert!(!disk.removable && !disk.read_only && disk.uses.is_empty());

    let (table, each, free) = parts(&disk);
    assert_eq!(table, Table::Gpt);
    let numbers: Vec<_> = each
        .iter()
        .map(|part| (part.number, part.start / MIB, part.length / MIB))
        .collect();
    // They are in the order of the disk, and not of their numbers.
    assert_eq!(
        numbers,
        [(1, 1, 40), (2, 41, 20), (4, 81, 20), (3, 101, 32)]
    );
    assert_eq!(free, [(61, 20), (133, 66)]);
    assert_eq!(
        (
            each[0].name.as_str(),
            each[1].name.as_str(),
            each[3].name.as_str()
        ),
        ("EFI system partition", "Größe", "")
    );
    assert_eq!(each[0].holds, holds("fat", "SYSTEM"));
    assert_eq!(each[1].holds, holds("ntfs", ""));
    assert_eq!(each[2].holds, Holds::Swap { asleep: false });
    let Holds::Filesystem {
        kind,
        name,
        used: Some(used),
        asleep: Some(false),
    } = &each[3].holds
    else {
        panic!("{each:?}")
    };
    assert_eq!((kind.as_str(), name.as_str()), ("ext4", "root"));
    assert!((MIB..16 * MIB).contains(used), "{used}");
}

#[tokio::test]
async fn either_half_of_a_table_will_do() {
    let computer = Computer::new();
    let disk = divided(&computer);
    let whole = computer.only().await;
    write(&disk, 200 * MIB - 512, &[0; 512]);
    assert_eq!(computer.only().await, whole);
    // The second half again, and the first one with a changed name in its first part.
    run("sgdisk", &["-e", text(&disk)], "");
    let whole = computer.only().await;
    write(&disk, 1024 + 56, b"X");
    assert_eq!(computer.only().await, whole);
    // With neither, nothing can be told.
    write(&disk, 200 * MIB - 512, &[0; 512]);
    assert_eq!(computer.only().await.has, Has::Whole(Holds::Unknown));
}

#[tokio::test]
async fn a_table_that_was_written_for_a_smaller_disk_leaves_the_rest_free() {
    let computer = Computer::new();
    let small = computer.0.path().join("small");
    File::create(&small)
        .expect("made")
        .set_len(20 * MIB)
        .expect("made");
    run(
        "sfdisk",
        &["-q", text(&small)],
        "label: gpt\nstart=2048, size=20480\n",
    );
    let disk = computer.disk("sda", 100, "ata1/host0");
    write(&disk, 0, &fs::read(small).expect("read"));
    let disk = computer.only().await;
    assert_eq!(disk.attached, "ata");
    assert_eq!(parts(&disk).2, [(11, 88)]);
}

#[tokio::test]
async fn a_table_for_sectors_of_another_size_is_told_from_no_table() {
    let computer = Computer::new();
    divided(&computer);
    computer.put("sys/block/nvme0n1/queue/logical_block_size", "4096\n");
    let listed = computer.only().await;
    assert_eq!((listed.sector, listed.has), (4096, Has::Missized(512)));
    computer.put("sys/block/nvme0n1/queue/logical_block_size", "512\n");
    assert_eq!(parts(&computer.only().await).1.len(), 4);
}

#[tokio::test]
async fn an_mbr_is_listed_with_the_parts_of_its_extended_part() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 100, "usb1/1-2");
    let layout = "label: dos\nstart=2048, size=20480, type=7, bootable\nstart=40960, size=122880, type=5\n\
        start=43008, size=20480, type=83\nstart=65536, size=20480, type=83\nstart=90112, size=2048, type=83\n";
    run(
        "sfdisk",
        &["-q", text(&disk)],
        &layout
            .replacen("start=43008", "/dev/x5: start=43008", 1)
            .replace("start=65536", "/dev/x6: start=65536")
            .replace("start=90112", "/dev/x7: start=90112"),
    );
    fill(&disk, 21 * MIB, 10, "mke2fs", &["-q", "-t", "ext2"]);
    let disk = computer.only().await;
    let (table, each, free) = parts(&disk);
    assert_eq!((table, disk.attached.as_str()), (Table::Mbr, "usb"));
    let numbers: Vec<_> = each
        .iter()
        .map(|part| (part.number, part.start / MIB, part.length / MIB))
        .collect();
    assert_eq!(numbers, [(1, 1, 10), (5, 21, 10), (6, 32, 10), (7, 44, 1)]);
    assert_eq!(free, [(11, 10), (31, 1), (42, 2), (45, 54)]);
    assert!(matches!(&each[1].holds, Holds::Filesystem { kind, .. } if kind == "ext2"));
    assert_eq!(each[0].holds, Holds::Empty);
}

#[tokio::test]
async fn an_mbr_whose_extended_part_goes_in_a_circle_is_read_to_an_end() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 10, "x");
    let mut sector = [0; 512];
    sector[510..].copy_from_slice(&[0x55, 0xAA]);
    let mut entry = |at: usize, kind: u8, start: u32, length: u32| {
        sector[446 + 16 * at + 4] = kind;
        sector[446 + 16 * at + 8..][..4].copy_from_slice(&start.to_le_bytes());
        sector[446 + 16 * at + 12..][..4].copy_from_slice(&length.to_le_bytes());
        sector
    };
    write(&disk, 0, &entry(0, 5, 2048, 4096));
    entry(0, 0x83, 1, 1);
    // The next one is where this one is.
    write(&disk, MIB, &entry(1, 5, 0, 4096));
    assert_eq!(parts(&computer.only().await).1.len(), 128);
}

#[tokio::test]
async fn a_filesystem_with_no_table_is_no_mbr() {
    for (tool, with, kind) in [
        ("mkfs.fat", vec!["-F", "16"], "fat"),
        ("mkfs.fat", vec!["-F", "12"], "fat"),
        ("mkntfs", vec!["-F", "-Q", "-q"], "ntfs"),
    ] {
        let computer = Computer::new();
        let disk = computer.disk("sda", 16, "x");
        fill(&disk, 0, 16, tool, &with);
        let disk = computer.only().await;
        assert_eq!(
            (&disk.has, disk.attached.as_str()),
            (&Has::Whole(holds(kind, "")), "")
        );
    }
}

#[tokio::test]
async fn what_uses_a_disk_is_told_with_the_part_that_it_uses() {
    let computer = Computer::new();
    divided(&computer);
    computer.put("sys/block/nvme0n1/dev", "259:0\n");
    computer.part("nvme0n1", "nvme0n1p1", MIB, "259:1");
    computer.part("nvme0n1", "nvme0n1p2", 41 * MIB, "259:2");
    computer.part("nvme0n1", "nvme0n1p3", 101 * MIB, "259:3");
    computer.part("nvme0n1", "nvme0n1p4", 81 * MIB, "259:4");
    // The kernel still has this one, and the table hasn't.
    computer.part("nvme0n1", "nvme0n1p9", 61 * MIB, "259:9");
    computer.put("sys/block/nvme0n1/nvme0n1p2/holders/dm-0", "");
    computer.put("sys/block/nvme0n1/nvme0n1p2/holders/md1", "");
    computer.put("sys/block/dm-0/dm/name", "win-crypt\n");
    computer.put(
        "proc/self/mountinfo",
        "22 1 0:21 / /proc rw - proc proc rw\n\
         23 1 259:1 / /boot/efi\\040x\\134 rw,relatime shared:2 - vfat /dev/nvme0n1p1 rw\n\
         24 1 259:1 / /boot/efi\\040x\\134 rw,relatime shared:2 - vfat /dev/nvme0n1p1 rw\n\
         25 1 0:44 /home /home rw shared:3 master:1 - btrfs /dev/nvme0n1p3 rw\n\
         26 1 259:9 / /old rw - ext4 /dev/nvme0n1p9 rw\n\
         cut short\n",
    );
    computer.put(
        "proc/swaps",
        "Filename\tType\tSize\tUsed\tPriority\n/dev/nvme0n1p4          partition\t20476\t0\t-2\n",
    );
    computer.put("proc/77/comm", "dd\n");
    computer.put("proc/77/fd/x", "");
    symlink("/dev/nvme0n1", computer.0.path().join("proc/77/fd/3")).expect("linked");
    symlink("/dev/nvme0n1p3", computer.0.path().join("proc/77/fd/4")).expect("linked");
    symlink("/home/nvme0n1p3", computer.0.path().join("proc/77/fd/5")).expect("linked");
    // This program reads the disks itself.
    let own = format!("proc/{}", std::process::id());
    computer.put(&format!("{own}/fd/x"), "");
    symlink("/dev/nvme0n1", computer.0.path().join(own).join("fd/3")).expect("linked");

    let disk = computer.only().await;
    assert_eq!(
        disk.uses,
        [Use::Open("dd".to_owned()), Use::Mounted("/old".to_owned())]
    );
    let each = parts(&disk).1;
    assert_eq!(each[0].uses, [Use::Mounted("/boot/efi x\\".to_owned())]);
    assert_eq!(
        each[1].uses,
        [
            Use::Under("win-crypt".to_owned()),
            Use::Under("md1".to_owned())
        ]
    );
    assert_eq!(each[2].uses, [Use::Swap]);
    assert_eq!(
        each[3].uses,
        [Use::Mounted("/home".to_owned()), Use::Open("dd".to_owned())]
    );
}

#[tokio::test]
async fn the_etag_changes_with_the_disk_and_not_with_its_use() {
    let computer = Computer::new();
    let disk = divided(&computer);
    let etag = computer.only().await.etag;
    computer.put(
        "proc/self/mountinfo",
        "23 1 0:1 / /boot rw - btrfs /dev/nvme0n1 rw\n",
    );
    // An ext4 filesystem with fewer free blocks.
    write(&disk, 101 * MIB + 1024 + 12, &[1, 0]);
    let used = computer.only().await;
    assert_eq!((used.uses.len(), used.etag), (1, etag));

    // Another filesystem of the same kind, with the same name.
    fill(
        &disk,
        101 * MIB,
        32,
        "mke2fs",
        &["-q", "-t", "ext4", "-L", "root"],
    );
    let made_again = computer.only().await.etag;
    assert_ne!(made_again, etag);
    // The same parts, with other identifiers.
    run("sfdisk", &["-q", "--wipe", "never", text(&disk)], LAYOUT);
    let divided_again = computer.only().await.etag;
    assert_ne!(divided_again, made_again);
    // Another disk, with all the same on it.
    computer.put("sys/block/nvme0n1/serial", "2");
    assert_ne!(computer.only().await.etag, divided_again);
}

#[tokio::test]
async fn a_serial_comes_from_wherever_the_disk_has_it() {
    let computer = Computer::new();
    computer.disk("sda", 2, "pci0/usb2/2-1/host3");
    let serial = async || computer.only().await.serial;
    assert_eq!(serial().await, "");
    computer.put("sys/block/sda/wwid", "naa.5\n");
    assert_eq!(serial().await, "naa.5");
    computer.put("sys/devices/pci0/usb2/2-1/idVendor", "0781\n");
    assert_eq!(serial().await, "naa.5");
    computer.put("sys/devices/pci0/usb2/2-1/serial", "4C53\n");
    assert_eq!(serial().await, "4C53");
    computer.put(
        "sys/devices/pci0/usb2/2-1/host3/vpd_pg80",
        b"\0\x80\0\x08  WD-9 \0",
    );
    assert_eq!(serial().await, "WD-9");
    computer.put("sys/block/sda/serial", "V1\n");
    assert_eq!(serial().await, "V1");
}

#[tokio::test]
async fn only_disks_are_listed() {
    let computer = Computer::new();
    computer.disk("sda", 2, "ata1/x");
    computer.put("sys/block/sda/removable", "1\n");
    computer.put("sys/block/sda/ro", "1\n");
    // An empty card reader, a second way to a disk, and a file that is used as a disk.
    computer.disk("sdb", 0, "x");
    computer.disk("sdc", 2, "x");
    computer.put("sys/block/sdc/hidden", "1\n");
    computer.put("sys/block/loop0/size", "4096\n");
    computer.put("sys/block/loop0/loop/backing_file", "/disk\n");
    let disk = computer.only().await;
    assert_eq!(disk.name, "sda");
    assert!(disk.removable && disk.read_only);
}

#[tokio::test]
async fn a_disk_that_is_gone_is_not_read_and_a_computer_with_no_disks_to_tell_says_so() {
    let computer = Computer::new();
    let disk = computer.disk("cciss!c0d0", 2, "x");
    let why = Holds::Unread("No such file or directory".to_owned());
    assert_eq!(computer.only().await.has, Has::Whole(why));
    // The kernel has a slash in a name as an exclamation mark.
    fs::create_dir(computer.0.path().join("dev/cciss")).expect("made");
    fs::rename(disk, computer.0.path().join("dev/cciss/c0d0")).expect("moved");
    assert_eq!(computer.only().await.has, Has::Whole(Holds::Empty));

    fs::remove_dir_all(computer.0.path().join("sys")).expect("removed");
    let why = NotListed::Unlisted("No such file or directory".to_owned());
    assert_eq!(computer.list().await, Err(why));
}

#[tokio::test]
async fn no_more_than_sixteen_users_are_told_of() {
    let computer = Computer::new();
    computer.disk("sda", 2, "x");
    computer.put("sys/block/sda/dev", "8:0\n");
    let mounts = (0..40).map(|n| format!("{n} 1 8:0 / /mnt/{n} rw - ext4 /dev/sda rw\n"));
    computer.put("proc/self/mountinfo", mounts.collect::<String>());
    assert_eq!(computer.only().await.uses.len(), 16);
}

/// An entry of an MBR, or of a link in an extended part.
fn slot(kind: u8, start: u32, length: u32) -> [u8; 16] {
    let mut entry = [0; 16];
    entry[4] = kind;
    entry[8..12].copy_from_slice(&start.to_le_bytes());
    entry[12..].copy_from_slice(&length.to_le_bytes());
    entry
}

fn sector(slots: [[u8; 16]; 4]) -> Vec<u8> {
    [&[0; 446][..], slots.as_flattened(), &[0x55, 0xAA]].concat()
}

const NONE: [u8; 16] = [0; 16];

fn numbered(disk: &Disk) -> Vec<(u64, u64, u64)> {
    let parts = parts(disk).1.into_iter();
    parts
        .map(|part| (part.number, part.start / 512, part.length / 512))
        .collect()
}

#[tokio::test]
async fn an_mbr_is_read_as_linux_reads_it() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 100, "x");
    // A part of kind 0, as on a disk image to install from, and an extended one.
    write(
        &disk,
        0,
        &sector([
            slot(0, 2048, 20480),
            slot(0xEF, 22528, 2048),
            slot(0x0F, 40960, 81920),
            NONE,
        ]),
    );
    // The first link has no part, and the next has its two the other way round.
    write(
        &disk,
        40960 * 512,
        &sector([NONE, slot(5, 2048, 4096), NONE, NONE]),
    );
    let turned = [
        slot(0x85, 10240, 8192),
        slot(0x83, 2048, 2048),
        slot(0x83, 6144, 1024),
        slot(0x83, 6144, 81920),
    ];
    write(&disk, 43008 * 512, &sector(turned));
    write(
        &disk,
        51200 * 512,
        &sector([slot(0x83, 2048, 2048), NONE, NONE, NONE]),
    );
    let listed = computer.only().await;
    let expected = [
        (1, 2048, 20480),
        (2, 22528, 2048),
        (5, 45056, 2048),
        (6, 49152, 1024),
        (7, 53248, 2048),
    ];
    assert_eq!(numbered(&listed), expected);
}

#[tokio::test]
async fn an_mbr_for_sectors_of_another_size_is_told_by_what_is_on_its_parts() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 100, "x");
    write(&disk, 0, &sector([slot(0x83, 256, 5120), NONE, NONE, NONE]));
    // With nothing known on its parts, there is nothing to tell by.
    assert_eq!(numbered(&computer.only().await), [(1, 256, 5120)]);
    fill(&disk, MIB, 20, "mke2fs", &["-q", "-t", "ext4"]);
    let photos = computer.only().await;
    assert_eq!(photos.has, Has::Missized(4096));
    // Divided in another way, it is another disk.
    write(&disk, 0, &sector([slot(0x83, 256, 5121), NONE, NONE, NONE]));
    let other = computer.only().await;
    assert_eq!(other.has, Has::Missized(4096));
    assert_ne!(other.etag, photos.etag);
    computer.put("sys/block/sda/queue/logical_block_size", "4096");
    assert_eq!(parts(&computer.only().await).1[0].start, MIB);
}

#[tokio::test]
async fn a_mark_that_the_whole_disk_has_hides_no_parts() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 100, "x");
    write(&disk, 512, b"LABELONE");
    write(&disk, 512 + 24, b"LVM2 001");
    let member = Holds::Member("lvm".to_owned());
    let whole = computer.only().await;
    assert_eq!(
        (&whole.has, &whole.also),
        (&Has::Whole(member.clone()), &None)
    );
    run(
        "sfdisk",
        &["-q", "--wipe", "never", text(&disk)],
        "label: dos\nstart=2048, size=20480\n",
    );
    let divided = computer.only().await;
    assert_eq!(numbered(&divided), [(1, 2048, 20480)]);
    assert_eq!(divided.also, Some(member));
    write(&disk, 512, &[0; 512]);
    let unmarked = computer.only().await;
    assert_eq!(unmarked.also, None);
    assert_ne!(unmarked.etag, divided.etag);
}

#[tokio::test]
async fn each_disk_of_a_mounted_btrfs_is_in_use() {
    let computer = Computer::new();
    for (name, numbers) in [("sda", "8:0"), ("sdb", "8:16"), ("sdc", "8:32")] {
        computer.disk(name, 2, name);
        computer.put(&format!("sys/block/{name}/dev"), numbers);
    }
    computer.put("sys/fs/btrfs/features/x", "");
    computer.put("sys/fs/btrfs/0a1b/devices/sda", "");
    computer.put("sys/fs/btrfs/0a1b/devices/sdb", "");
    computer.put(
        "proc/self/mountinfo",
        "25 1 0:44 / /pool rw - btrfs /dev/sda rw\n26 1 0:44 /a /a rw - btrfs /dev/sda rw\n",
    );
    let disks = computer.list().await.expect("listed");
    let uses = [
        Use::Mounted("/pool".to_owned()),
        Use::Mounted("/a".to_owned()),
    ];
    assert_eq!(
        (&disks[0].uses[..], &disks[1].uses[..], &disks[2].uses[..]),
        (&uses[..], &uses[..], &[][..])
    );
}

#[tokio::test]
async fn a_part_that_goes_on_past_the_end_is_looked_at_as_far_as_the_disk_goes() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 10, "x");
    write(
        &disk,
        0,
        &sector([slot(0x83, 16384, 40960), NONE, NONE, NONE]),
    );
    let disk = computer.only().await;
    let part = parts(&disk).1[0];
    assert_eq!((part.length, &part.holds), (20 * MIB, &Holds::Empty));
}

#[tokio::test]
async fn a_table_is_there_on_a_disk_of_two_mebibytes_and_on_none_smaller() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 2, "x");
    write(
        &disk,
        0,
        &sector([slot(0x83, 2048, 1024), NONE, NONE, NONE]),
    );
    assert_eq!(numbered(&computer.only().await), [(1, 2048, 1024)]);
    computer.put("sys/block/sda/size", "4095");
    assert_eq!(computer.only().await.has, Has::Whole(Holds::Unknown));
}

#[tokio::test]
async fn an_extended_part_that_is_not_on_the_disk_has_no_parts() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 10, "x");
    write(
        &disk,
        0,
        &sector([slot(0x83, 2048, 2048), slot(5, 400_000, 100), NONE, NONE]),
    );
    assert_eq!(numbered(&computer.only().await), [(1, 2048, 2048)]);
    // It can begin in the last sector.
    write(
        &disk,
        0,
        &sector([slot(0x83, 2048, 2048), slot(5, 20479, 100), NONE, NONE]),
    );
    write(
        &disk,
        20479 * 512,
        &sector([slot(0x83, 0, 1), NONE, NONE, NONE]),
    );
    assert_eq!(
        numbered(&computer.only().await),
        [(1, 2048, 2048), (5, 20479, 1)]
    );
    // Nor is one there that begins where the disk ends.
    write(
        &disk,
        0,
        &sector([slot(0x83, 2048, 2048), slot(5, 20480, 100), NONE, NONE]),
    );
    assert_eq!(numbered(&computer.only().await), [(1, 2048, 2048)]);
}

#[tokio::test]
async fn the_last_two_entries_of_an_extended_part_count_up_to_its_very_end() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 10, "x");
    write(&disk, 0, &sector([slot(5, 4096, 2048), NONE, NONE, NONE]));
    let link = |third, fourth| {
        write(
            &disk,
            4096 * 512,
            &sector([slot(0x83, 1, 10), slot(0x83, 2040, 100), third, fourth]),
        )
    };
    link(slot(0x83, 2000, 48), slot(0x83, 2000, 49));
    let mut parts = numbered(&computer.only().await);
    parts.sort_unstable();
    assert_eq!(parts, [(5, 4097, 10), (6, 6136, 100), (7, 6096, 48)]);
}

#[tokio::test]
async fn a_table_that_makes_sense_as_it_is_is_read_so_whatever_else_it_could_be() {
    let computer = Computer::new();
    let disk = computer.disk("sda", 40, "x");
    write(
        &disk,
        0,
        &sector([slot(0x83, 2048, 4096), NONE, NONE, NONE]),
    );
    // There is a filesystem where the part is, and one where it would be if the sectors were of 4096 bytes.
    for at in [MIB, 8 * MIB] {
        fill(&disk, at, 2, "mke2fs", &["-q", "-t", "ext4"]);
    }
    assert_eq!(numbered(&computer.only().await), [(1, 2048, 4096)]);
}

#[test]
fn where_the_system_has_a_part_is_known() {
    use crate::server::Computer as _;
    let computer = Computer::new();
    computer.disk("sda", 10, "x");
    computer.part("sda", "sda1", MIB, "8:1");
    computer.put("sys/block/sda/sda1/size", "4096\n");
    let disks = MadeUp::at(computer.path()).disks().expect("read");
    let parts: Vec<_> = disks[0]
        .parts
        .iter()
        .map(|part| (part.number, part.start, part.length))
        .collect();
    assert_eq!(parts, [(1, MIB, 2 * MIB)]);
}
