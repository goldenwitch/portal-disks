// SPDX-License-Identifier: BUSL-1.1
//! An application whose server runs without Linux, over a session in memory.

use contracts_behaviors::testing::sides_as;
use contracts_portal::memory::Memory;

use crate::elsewhere::Elsewhere;
use crate::server::Computer;
use crate::{
    Change, Client, ClientJournal, Etag, FolderJournal, Name, NotListed, Outcome, Server, Target,
    Why, disks,
};

const WHY: &str = "Portal Disks sees and changes the disks of a computer with Linux only";

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_linux_says_so_and_changes_nothing() {
    let server = Server::of(Elsewhere);
    // Where there is no Linux, that is what an application has.
    #[cfg(not(target_os = "linux"))]
    let server = {
        drop(server);
        Server::new()
    };
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, _session) = sides.expect("both sides");
    let kept = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    let journal = FolderJournal::at(kept.path().join("journal")).expect("a journal");
    let client = Client::<Memory>::bindings(Some(std::sync::Arc::new(journal)))
        .run(client)
        .expect("the client");
    let serving = server.bindings().run(serving).expect("the server");
    server.attach(ClientJournal::new(serving.kinds()));
    let client = Client::new(client.kinds());

    let listing = client.list().await.expect("asked").whole().await;
    assert_eq!(listing, Err(NotListed::Unlisted(WHY.to_owned())));
    let target = Target {
        model: String::new(),
        serial: String::new(),
        length: 1 << 20,
        etag: Etag([0; 32]),
    };
    let name = Name::new();
    let change = Change::Delete { number: 1 };
    let mut changing = client.make(name, &target, &change).await.expect("asked");
    let why = Why::Unlisted(WHY.to_owned());
    assert_eq!(changing.outcome().await, Ok(Outcome::NotDone(why)));
    // Nothing was begun, so the journal has nothing of it.
    assert_eq!(client.changes().await, Ok(Vec::new()));
    client.forget(name).await.expect("forgotten");
    server.close().await;
    server.open();
    assert_eq!(server.under_way().len(), 0);
}

#[test]
fn nothing_there_can_be_opened_or_claimed() {
    let why = |error: std::io::Error| error.to_string();
    assert_eq!(Elsewhere.open("sda").err().map(why), Some(WHY.to_owned()));
    assert_eq!(
        Elsewhere.to_change("sda").err().map(why),
        Some(WHY.to_owned())
    );
    assert_eq!(
        Elsewhere.claim("sda", None).err().map(why),
        Some(WHY.to_owned())
    );
    assert!(
        !Elsewhere.is_held("sda")
            && !Elsewhere.take_up("sda")
            && !Elsewhere.has("sda", ".".as_ref())
    );
}
