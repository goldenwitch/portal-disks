# Portal Disks

A Rust library for seeing and changing another computer's disks: their partitions, the filesystems on them, and disk
images. The two computers connect through [Portal](https://github.com/goldenwitch/portal), so the other one needs no
public address. It is made for applications that connect two computers for their own reasons, such as one that rescues a
computer that won't start.

> [!WARNING]
> Portal Disks writes to disks as root, and a change that goes wrong can destroy everything on a disk. Have what
> matters elsewhere before you change one.

## What it does

- **[See the disks](docs/see-the-disks.md):** their partitions, what is on them, how much is free, and what has them in
  use. Nothing is written to a disk.
- **[Change the disks](docs/change-the-disks.md):** make, delete, resize and format partitions, give a disk an empty
  table, and write a disk image. A change that was cut off can be finished, and some can be reversed.

The computer with the disks runs Linux, and the program there is root. The other runs Linux or Windows.

## What it does not do

- **It doesn't choose who may change a disk.** With a journal attached, whoever is at the other side of the session can
  change each disk that isn't in use. The application decides whom it connects, and [which disks it
  protects](docs/change-the-disks.md#set-up-the-server).
- **It doesn't wipe.** Deleting a partition, or giving a disk an empty table, leaves most of what was there on the disk,
  where others can recover it.
- It doesn't undo a change that is done.
- It resizes NTFS and ext filesystems, and no others. It can erase encrypted, RAID and LVM partitions, and not resize
  them.

## Try it

You need git, the current stable Rust and, on Linux, the packages under [Develop it](#develop-it).

```sh
git clone https://github.com/goldenwitch/portal-disks
cd portal-disks
cargo test
```

The tests change disks that are files or in memory, and none of your computer's own. On Linux, the clone has to be on a
disk, and not in memory or in a container's own layer, where a journal can't be kept.

To use the library in an application of your own, start from [See the disks](docs/see-the-disks.md#set-up). To change a
disk that is a file, use [`Server::with_loops`](docs/change-the-disks.md).

## Design

[`design`](design) says what the library is to do, and is ahead of what it can:

- [The journeys](design/README.md): what people do with it, and how to tell that it worked.
- [How it works](design/how-it-works.md): listings, changes, the journal and the rules.
- [What becomes of a change](design/changes.md): its states, charted, and what is there after it was cut off.
- [Walkthroughs](design/walkthroughs.md): what happens, step by step, in each thing that a person does.
- [Vocabulary](design/vocabulary.md)

## Ask, or report a problem

[Open an issue](https://github.com/goldenwitch/portal-disks/issues). For a weakness that someone could use against
others, [report it privately](https://github.com/goldenwitch/portal-disks/security/advisories/new).

## Develop it

You need the current stable Rust. On Linux the tests also need `dosfstools`, `e2fsprogs`, `fdisk`, `fuse3`, `gdisk`,
`ntfs-3g` and `util-linux`, and to be allowed to use FUSE. One needs root and a loop device: `cargo test --lib --
--ignored`.

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
python3 model/change.py
ci/spdx.sh
```

`bench/linux.py` boots virtual machines, changes their disks, and stops some dead in the middle of a change. It says what it needs.

CI runs these on Linux and Windows. For the lines that a pull request changes, it also runs
[cargo-mutants](https://mutants.rs), which breaks the library in small ways, each of which has to make a test fail.

## Licensing

**Dual-license (BUSL-1.1 + Commercial):**

- **Community**: Business Source License 1.1 (BUSL-1.1) with an Additional Use Grant permitting Production Use if you
  and your affiliates made **less than 100 million US dollars** in combined gross revenue in the prior fiscal year.
  See [`LICENSE`](LICENSE).
- **Commercial/Enterprise**: available under a separate agreement. See [`COMMERCIAL-TERMS.md`](COMMERCIAL-TERMS.md).

*Change Date/License*: [`LICENSE`](LICENSE) specifies a Change License of **MIT** on **2030-11-28**.

Every source file opens with `SPDX-License-Identifier: BUSL-1.1`, which [`ci/spdx.sh`](ci/spdx.sh) checks; `ci/spdx.sh
--fix` adds it to new files.
