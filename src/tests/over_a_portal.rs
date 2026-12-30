// SPDX-License-Identifier: BUSL-1.1
//! Two real portals, over a network in memory.

use contracts_behaviors::Contracted;
use contracts_behaviors::testing::within;
use portal::Portal;
use portal_dropspot::testing::{Community, settings};

use super::{Held, MIB, known, serving};
use crate::{Client, disks};

#[tokio::test(start_paused = true)]
async fn a_listing_goes_on_after_the_connection_was_lost() {
    let disk = Held::of(vec![0; 2 * MIB as usize]);
    // More than are on their way at once, so that some are still to come when the connection is lost.
    let disks = (0..200).map(|n| (known(&n.to_string(), &disk), Some(disk.clone())));
    let (server, ..) = serving(disks.collect());
    let mut settings = settings(2);
    settings.extensions = contracts_portal::extensions(&disks::contract());
    settings.session = contracts_portal::session(&disks::contract(), settings.session);
    let community = Community::in_memory(settings).expect("a community");
    let (one, other) = (community.portal(), community.portal());
    let (one, other) = tokio::join!(
        Contracted::start(one.expect("a portal"), disks::server::SIDE),
        Contracted::start(other.expect("a portal"), disks::client::SIDE),
    );
    let _serving = server
        .bindings()
        .run(one.expect("a side"))
        .expect("the server");
    let running = Client::<Portal>::bindings(None)
        .run(other.expect("a side"))
        .expect("the client");
    let client = Client::new(running.kinds());
    let mut listing = within(client.list()).await.expect("asked");
    assert!(listing.next().await.expect("listed").is_some());

    let severed = running.side().session().sever_tunnels().await;
    assert!(severed > 0);
    assert_eq!(listing.whole().await.expect("listed").len(), 199);
}
