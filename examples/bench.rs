// SPDX-License-Identifier: BUSL-1.1
//! Sees and changes the disks of this computer, by commands. Both sides are in this one program, over a session in memory, so
//! it is a small application to read, and what `bench/linux.py` runs in a virtual machine.
//!
//! It changes the real disks of the computer that it runs on, and asks nothing before it does. Run it in a virtual machine.
//!
//! Usage, as root: `bench <journal's folder> <command>`, where a place or a length is in MiB:
//!   list
//!   make <serial> <start> <length> <ntfs|ext4|fat|none>
//!   delete <serial> <part>
//!   resize <serial> <part> <length>
//!   format <serial> <part|disk> <ntfs|ext4|fat|none>
//!   image <serial> <part|disk> <file>
//!   discard <serial> <part>
//!   mend <serial> <part>
//!   look <serial> <part|disk> <shell command, which is run in the folder that the files are in>
//!   left
//!   finish <file or -> | reverse

#[cfg(target_os = "linux")]
mod on_linux {
    use std::error::Error;
    use std::fs::File;
    use std::io::{self, Read};

    use contracts_behaviors::testing::sides_as;
    use contracts_portal::memory::Memory;
    use portal_disks::{
        Change, Changing, Client, Disk, FolderJournal, Format, Has, Is, Journal, Name, Outcome,
        Said, Server, Space, disks,
    };

    type Went<T> = Result<T, Box<dyn Error>>;

    const MIB: u64 = 1 << 20;

    /// Says that a record is safe, for `bench/linux.py` to stop the machine just then.
    struct Told(FolderJournal);

    impl Journal for Told {
        fn folder(&self) -> Option<std::path::PathBuf> {
            self.0.folder()
        }
        fn changes(&self) -> io::Result<Vec<Name>> {
            self.0.changes()
        }
        fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
            self.0.records(change)
        }
        fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
            self.0.add(change, record)?;
            println!("record {}", self.0.records(change)?.len());
            Ok(())
        }
        fn erase(&self, change: Name) -> io::Result<()> {
            self.0.erase(change)
        }
    }

    pub(super) async fn run(with: &[String]) -> Went<()> {
        let with: Vec<_> = with.iter().map(String::as_str).collect();
        let [folder, command @ ..] = &with[..] else {
            return Err("a folder for the journal is missing".into());
        };
        let (client, serving, _session) = sides_as(&disks::contract(), disks::client::SIDE).await?;
        let server = Server::new();
        server.attach(Told(FolderJournal::at(folder)?));
        let _serving = server
            .bindings()
            .run(serving)
            .map_err(|why| format!("{why:?}"))?;
        let running = Client::<Memory>::bindings(None)
            .run(client)
            .map_err(|why| format!("{why:?}"))?;
        let client = Client::new(running.kinds());
        match command {
            ["list"] => {
                for disk in client.list().await?.whole().await? {
                    show(&disk);
                }
                Ok(())
            }
            ["make", serial, start, length, format] => {
                let (start, length) = (start.parse::<u64>()? * MIB, length.parse::<u64>()? * MIB);
                change(
                    &client,
                    serial,
                    Change::Make {
                        start,
                        length,
                        format: kind(format)?,
                        name: String::new(),
                    },
                    None,
                )
                .await
            }
            ["delete", serial, part] => {
                change(
                    &client,
                    serial,
                    Change::Delete {
                        number: part.parse()?,
                    },
                    None,
                )
                .await
            }
            ["mend", serial, part] => {
                change(
                    &client,
                    serial,
                    Change::Mend {
                        number: part.parse()?,
                    },
                    None,
                )
                .await
            }
            ["discard", serial, part] => {
                change(
                    &client,
                    serial,
                    Change::Discard {
                        number: part.parse()?,
                    },
                    None,
                )
                .await
            }
            ["resize", serial, part, length] => {
                let length = length.parse::<u64>()? * MIB;
                change(
                    &client,
                    serial,
                    Change::Resize {
                        number: part.parse()?,
                        length,
                    },
                    None,
                )
                .await
            }
            ["format", serial, part, format] => {
                let format = Change::Format {
                    number: which(part)?,
                    format: kind(format)?,
                    name: String::new(),
                };
                change(&client, serial, format, None).await
            }
            ["image", serial, part, file] => {
                let length = Some(std::fs::metadata(file)?.len());
                let image = Change::Image {
                    number: which(part)?,
                    length,
                    mark: file.as_bytes().to_vec(),
                };
                change(&client, serial, image, Some(file)).await
            }
            ["look", serial, part, command] => {
                let disks = client.list().await?.whole().await?;
                let disk = disks.iter().find(|disk| disk.serial == *serial);
                let target = disk.ok_or("there is no such disk")?.target();
                let files = client.files(&target, which(part)?).await?;
                let mut shell = std::process::Command::new("sh");
                let ran = shell
                    .args(["-c", command])
                    .current_dir(files.folder())
                    .status()?;
                // Opened again at once, the server isn't in its own way.
                drop(files);
                drop(client.files(&target, which(part)?).await?);
                // It returns once the files are closed.
                server.close().await;
                ran.success()
                    .then_some(())
                    .ok_or("the command failed".into())
            }
            ["left"] => {
                for known in client.changes().await? {
                    println!("{} {:?} {:?}", known.name, known.is, known.change);
                }
                Ok(())
            }
            ["finish", file] => go_on(&client, Some(file)).await,
            ["reverse"] => go_on(&client, None).await,
            _ => Err("no such command: see the start of examples/bench.rs".into()),
        }
    }

    fn kind(format: &str) -> Went<Option<Format>> {
        Ok(match format {
            "ntfs" => Some(Format::Ntfs),
            "ext4" => Some(Format::Ext4),
            "fat" => Some(Format::Fat),
            "none" => None,
            _ => return Err("no such filesystem".into()),
        })
    }

    fn which(part: &str) -> Went<Option<u64>> {
        Ok(if part == "disk" {
            None
        } else {
            Some(part.parse()?)
        })
    }

    fn show(disk: &Disk) {
        let Disk {
            name,
            model,
            serial,
            attached,
            sector,
            ..
        } = disk;
        println!(
            "{name} model={model:?} serial={serial:?} attached={attached:?} sector={sector} mib={}",
            disk.length / MIB
        );
        disk.uses.iter().for_each(|by| println!("  {by}"));
        match &disk.has {
            Has::Parts(_, spaces) => {
                for space in spaces {
                    match space {
                        Space::Part(part) => {
                            println!(
                                "  part {} {}+{} {:?}",
                                part.number,
                                part.start / MIB,
                                part.length / MIB,
                                part.holds
                            );
                            part.uses.iter().for_each(|by| println!("    {by}"));
                        }
                        Space::Free { start, length } => {
                            println!("  free {}+{}", start / MIB, length / MIB)
                        }
                    }
                }
            }
            other => println!("  {other:?}"),
        }
    }

    async fn change(
        client: &Client<Memory>,
        serial: &str,
        change: Change,
        file: Option<&str>,
    ) -> Went<()> {
        let disks = client.list().await?.whole().await?;
        let disk = disks
            .iter()
            .find(|disk| disk.serial == serial)
            .ok_or("there is no such disk")?;
        let (name, target) = (Name::new(), disk.target());
        follow(client, client.make(name, &target, &change).await?, file).await
    }

    /// Finishes each change that was cut off, with `file` if it is a disk image, or reverses it.
    async fn go_on(client: &Client<Memory>, finish: Option<&str>) -> Went<()> {
        for known in client.changes().await? {
            match (known.is, finish) {
                (Is::CutOff(_), Some(file)) => {
                    follow(client, client.finish(known.name).await?, Some(file)).await?
                }
                (Is::CutOff(_), None) => {
                    follow(client, client.reverse(known.name).await?, None).await?
                }
                (Is::Over, file) => follow(client, client.follow(known.name).await?, file).await?,
                (Is::UnderWay, _) => {}
            }
        }
        Ok(())
    }

    async fn follow(
        client: &Client<Memory>,
        mut changing: Changing<Memory>,
        file: Option<&str>,
    ) -> Went<()> {
        loop {
            match changing.next().await? {
                Said::Far { done, of } => {
                    println!("far {} {}", done / MIB, of.unwrap_or_default() / MIB)
                }
                Said::Wants => {
                    let mut file = File::open(file.ok_or("a disk image is wanted")?)?;
                    let mut feeding = changing.feed().await?;
                    let mut bytes = vec![0; 1 << 20];
                    tokio::spawn(async move {
                        loop {
                            match file.read(&mut bytes) {
                                // Letting go of it says that no more can be had.
                                Err(_) => return,
                                Ok(0) => break,
                                // The change itself says why it takes no more.
                                Ok(read) if feeding.give(&bytes[..read]).await.is_err() => return,
                                Ok(_) => {}
                            }
                        }
                        let _ = feeding.end().await;
                    });
                }
                Said::Over(outcome) => {
                    println!("over {outcome:?}");
                    if matches!(outcome, Outcome::Done { .. } | Outcome::NotDone(_)) {
                        client.forget(changing.name()).await?;
                    }
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    on_linux::run(&std::env::args().skip(1).collect::<Vec<_>>()).await
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This changes the disks of a computer with Linux only.");
}
