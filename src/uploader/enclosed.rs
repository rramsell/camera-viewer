//! Whether Docker keeps the uploader away from the computer it runs on. An older Docker
//! ignores the setting for that in `compose.yaml`, or a network made before it was there may
//! still be in use, and neither says so. So the uploader looks for itself.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use tokio::net::{lookup_host, UdpSocket};
use tokio::time::sleep;

pub const REFUSAL: &str = "not started: Docker lets the uploader reach the computer it runs on. \
    Saving needs Docker 28 or later. If you have that, run `just down`, then `just up`.";

/// The others on its networks, by their names in `compose.yaml`.
const NEIGHBOURS: [&str; 2] = ["viewer", "proxy"];

/// Docker gives its computer the first address of a network, unless the network is isolated.
/// Then a container may have it. So: does that address answer, and is it nobody we know?
pub async fn host_is_near() -> bool {
    // Only Linux has these files, and only there does this run for real.
    for first in first_addresses(&read("/proc/net/route")) {
        // Asked again, because a neighbour that is just starting may not have its name yet.
        let mut strange = 0;
        while answers(first).await && !is_neighbour(first).await {
            strange += 1;
            if strange == 3 {
                return true;
            }
            sleep(Duration::from_secs(1)).await;
        }
    }
    false
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The first address of each network that this container is on, from `/proc/net/route`.
fn first_addresses(routes: &str) -> Vec<Ipv4Addr> {
    let parse = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // As in memory, so the first byte of the address is the lowest.
        let number = |n: usize| u32::from_str_radix(fields.get(n)?, 16).ok();
        let (network, gateway, mask) = (number(1)?, number(2)?, number(7)?);
        let direct = gateway == 0 && mask != 0;
        direct.then(|| Ipv4Addr::from(network.swap_bytes() + 1))
    };
    routes.lines().skip(1).filter_map(parse).collect()
}

/// Whether anything has this address, whatever a firewall there lets through: to send
/// something, Linux must first ask who has it.
async fn answers(address: Ipv4Addr) -> bool {
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0").await else {
        return false;
    };
    // Port 9 is for discarding what comes.
    let sent = socket.connect((address, 9)).await.is_ok() && socket.send(b"?").await.is_ok();
    let own = socket.local_addr().is_ok_and(|a| a.ip() == address);
    if own || !sent {
        return false;
    }
    for _ in 0..20 {
        if has_answered(&read("/proc/net/arp"), address) {
            return true;
        }
        sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Reads `/proc/net/arp`.
fn has_answered(table: &str, address: Ipv4Addr) -> bool {
    table.lines().skip(1).any(|line| {
        let mut fields = line.split_whitespace();
        let same = fields.next() == Some(&address.to_string());
        let flags = fields.nth(1).and_then(|f| f.strip_prefix("0x"));
        let complete = flags.and_then(|f| u32::from_str_radix(f, 16).ok());
        same && complete.is_some_and(|f| f & 2 != 0)
    })
}

async fn is_neighbour(address: Ipv4Addr) -> bool {
    for name in NEIGHBOURS {
        if let Ok(mut found) = lookup_host((name, 0)).await {
            if found.any(|a| a.ip() == IpAddr::V4(address)) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_address_of_each_network_is_found() {
        let routes =
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            eth0\t00000000\t010011AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
            eth0\t000013AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
            eth1\t10B2A8C0\t00000000\t0001\t0\t0\t0\tF0FFFFFF\t0\t0\t0\n";
        let want: [Ipv4Addr; 2] = [[172, 19, 0, 1].into(), [192, 168, 178, 17].into()];
        assert_eq!(first_addresses(routes), want);
        for nothing in ["", "Iface\n", "Iface\neth0 x y\n"] {
            assert_eq!(first_addresses(nothing), [] as [Ipv4Addr; 0]);
        }
    }

    #[test]
    fn only_a_complete_entry_is_an_answer() {
        let table =
            "IP address       HW type     Flags       HW address            Mask     Device\n\
            172.20.0.1       0x1         0x2         e6:ca:c2:6e:8f:81     *        eth0\n\
            172.21.0.1       0x1         0x0         00:00:00:00:00:00     *        eth1\n";
        assert!(has_answered(table, [172, 20, 0, 1].into()));
        assert!(!has_answered(table, [172, 21, 0, 1].into()));
        assert!(!has_answered(table, [172, 20, 0, 10].into()));
    }
}
