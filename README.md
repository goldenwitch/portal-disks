# Portal Disks

A Rust library for seeing and changing the disks of another computer: the partitions, the filesystems on them, and disk
images. The two computers connect through [Portal](https://github.com/goldenwitch/portal). One of the two, whichever it
is, needs an address that the other can reach. Portal Disks is made for applications that connect two computers for
reasons of their own, such as rescuing a computer that won't start.

> [!WARNING]
> Portal Disks writes to disks as root, and a change that goes wrong can destroy everything on a disk. Before you
> change a disk, copy what matters on it to somewhere else.

## What the library does

- **[See the disks](docs/see-the-disks.md):** the partitions of each disk, what is on each partition, how much of the
  disk is in no partition, and what is using the disk.
- **[Open the files](docs/open-the-files.md):** read the files of a partition, without changing anything on the disk.
- **[Change the disks](docs/change-the-disks.md):** make, delete and format partitions, resize partitions, give a disk
  an empty partition table, and write a disk image. A change that was cut off can be finished, and some kinds of change
  can be reversed instead.

| | Linux | Windows |
| --- | --- | --- |
| Share its disks | ✓, as root | |
| See and change the disks of the other computer, and open their files | ✓ | ✓ |

| | NTFS | ext4 | ext2 and ext3 | FAT |
| --- | --- | --- | --- | --- |
| Format a partition | ✓ | ✓ | | ✓ |
| Resize a partition | ✓ | ✓ | ✓ | |
| Open the files | ✓ | ✓ | ✓ | ✓ |

The files of exFAT, XFS, Btrfs and ISO 9660 can be opened too.

Whoever is at the computer that asks can read every file, and can change every disk that isn't in use on the computer with the disks, except the
disks and partitions that the application [protects](docs/change-the-disks.md#set-up-the-server). Deleting a partition,
or giving a disk an empty partition table, doesn't erase the old data: most of it stays on the disk, where a data
recovery program can find it.

## Try it

You need git, the current stable Rust and, on Linux, the packages under [Develop it](#develop-it).

```sh
git clone https://github.com/goldenwitch/portal-disks
cd portal-disks
cargo test
```

The tests change stand-ins for disks, which are files or in memory, and leave your computer's own disks alone. On Linux,
the tests keep records in the clone. Clone to a folder that is kept on a disk, since the tests fail in a folder that is
in memory or in a container's own layer.

To use the library in an application of your own, start from [See the disks](docs/see-the-disks.md#set-up).

## Design

[`docs`](docs) says how to do what the library does. [`design`](design) says what the library is designed to do:

- [The journeys](design/README.md): what people do with the library, and how they can tell that a journey worked.
- [How it works](design/how-it-works.md): listings, changes, the journal and the rules.
- [What becomes of a change](design/changes.md): the states of a change, charted, and what is on the disk after a change
  was cut off.
- [Walkthroughs](design/walkthroughs.md): what happens, step by step, in each action.
- [Vocabulary](design/vocabulary.md)

## Ask, or report a problem

[Open an issue](https://github.com/goldenwitch/portal-disks/issues) to ask a question or report a problem. Report a
weakness that someone could use against others
[privately](https://github.com/goldenwitch/portal-disks/security/advisories/new).

## Develop it

You need the current stable Rust. On Linux the tests also need `dosfstools`, `e2fsprogs`, `fdisk`, `fuse3`, `gdisk`,
`ntfs-3g` and `util-linux`, and to be allowed to use FUSE. A few tests need root, `btrfs-progs`, `xfsprogs`, and a disk
that the kernel makes in memory: `sudo modprobe scsi_debug dev_size_mb=200`, and then `cargo test --lib -- --ignored`.

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
python3 model/change.py
ci/spdx.sh
```

CI runs these commands on Linux and Windows. For the lines that a pull request changes, CI also runs
[cargo-mutants](https://mutants.rs), which breaks the library in small ways. Each break has to make a test fail.

`bench/linux.py` boots virtual machines, changes their disks, and cuts the power of some of the machines in the middle
of a change. The top of the script lists what it needs.

## Licensing

**Dual-license (BUSL-1.1 + Commercial):**

- **Community**: Business Source License 1.1 (BUSL-1.1) with an Additional Use Grant permitting Production Use if you
  and your affiliates made **less than 100 million US dollars** in combined gross revenue in the prior fiscal year.
  See [`LICENSE`](LICENSE).
- **Commercial/Enterprise**: available under a separate agreement. See [`COMMERCIAL-TERMS.md`](COMMERCIAL-TERMS.md).

*Change Date/License*: [`LICENSE`](LICENSE) specifies a Change License of **MIT** on **2030-11-28**.

Every source file opens with `SPDX-License-Identifier: BUSL-1.1`, which [`ci/spdx.sh`](ci/spdx.sh) checks; `ci/spdx.sh
--fix` adds it to new files.
