# Portal Disks

A library for seeing and changing another computer's disks. The two connect through
[Portal](https://github.com/goldenwitch/portal), so the other one needs no public address. It is made for applications
that connect computers for their own reasons, such as [Portal Rescue](https://github.com/goldenwitch/portal-rescue).

[`docs`](docs) says how to do each thing that the library can do:

- [See the disks](docs/see-the-disks.md)
- [Change the disks](docs/change-the-disks.md)

[`design`](design) says what the library is to do, and is ahead of what it can:

- [The journeys](design/README.md): what people do with it, and how to tell that it worked.
- [How it works](design/how-it-works.md): listings, changes, the journal and the rules.
- [What becomes of a change](design/changes.md): its states, charted, and what is there after it was cut off.
- [Walkthroughs](design/walkthroughs.md): what happens, step by step, in each thing that a person does.
- [Vocabulary](design/vocabulary.md)

## Develop it

You need the current stable Rust. On Linux the tests also need `dosfstools`, `e2fsprogs`, `fdisk`, `fuse3`, `gdisk`,
`ntfs-3g` and `util-linux`, and to be allowed to use FUSE. One needs root, and a disk that the kernel makes in memory:
`sudo modprobe scsi_debug dev_size_mb=200`, and then `cargo test --lib -- --ignored`.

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
