//! Stable, stateless HTTP routing. The v1 encodings and rounding rules are
//! cross-release contracts. Never take a credential or a raw header as input.
use crate::model::{Endpoint, Service};
use sha2::{Digest, Sha256};
use std::{cmp::Ordering, net::IpAddr};

#[cfg(test)]
mod tests;

/// Request-local only. Never expose the digest in diagnostics, even via Debug.
#[derive(Clone, Copy)]
pub(crate) struct Key([u8; 32]);

/// Prepared once per configured node, independent of health, order and weight.
#[derive(Clone, Copy)]
pub(crate) struct EndpointTag([u8; 32]);

fn digest(fields: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for field in fields {
        // Inputs are bounded identifiers, hosts, addresses or fixed-size hashes.
        hash.update((field.len() as u32).to_be_bytes());
        hash.update(field);
    }
    hash.finalize().into()
}

fn word(fields: &[&[u8]]) -> u64 {
    u64::from_be_bytes(digest(fields)[..8].try_into().unwrap())
}

impl Key {
    pub(crate) fn client_ip(route_id: &str, peer: IpAddr) -> Self {
        // Include the address family in the length-prefixed address field.
        let mut address = [0; 17];
        let len = match peer.to_canonical() {
            IpAddr::V4(ip) => {
                address[0] = 4;
                address[1..5].copy_from_slice(&ip.octets());
                5
            }
            IpAddr::V6(ip) => {
                address[0] = 6;
                address[1..].copy_from_slice(&ip.octets());
                17
            }
        };
        Self(digest(&[
            b"gp.affinity.v1.ip",
            route_id.as_bytes(),
            &address[..len],
        ]))
    }

    pub(crate) fn consumer(route_id: &str, policy_id: &str, consumer_id: &str) -> Self {
        Self(digest(&[
            b"gp.affinity.v1.consumer",
            route_id.as_bytes(),
            policy_id.as_bytes(),
            consumer_id.as_bytes(),
        ]))
    }

    pub(crate) fn bucket(&self) -> u8 {
        let x = word(&[b"gp.affinity.v1.canary", &self.0]);
        ((u128::from(x) * 100) >> 64) as u8
    }

    pub(crate) fn cost(&self, tag: &EndpointTag) -> u64 {
        cost(word(&[b"gp.affinity.v1.rank", &self.0, &tag.0]))
    }
}

impl EndpointTag {
    pub(crate) fn new(service: &Service, endpoint: &Endpoint) -> Self {
        let (host, port) = endpoint.identity();
        Self(digest(&[
            b"gp.affinity.v1.endpoint",
            service.id.as_bytes(),
            service.protocol.as_bytes(),
            host.as_bytes(),
            &port.to_be_bytes(),
        ]))
    }
}

/// Weighted rendezvous uses -log2(U) / weight. Compute the numerator in Q32
/// with integer arithmetic so a platform math library cannot change a winner.
fn cost(x: u64) -> u64 {
    // The odd midpoint of each pair of inputs gives 0 < U = h / 2^64 < 1.
    let h = x | 1;
    let shift = h.leading_zeros();
    let mut z = h << shift;
    let mut fraction = 0u64;
    for _ in 0..32 {
        // z is in [2^63, 2^64). Only the square needs the full 128 bits.
        // Its top bit selects a shift of 63 or 64, restoring the same range.
        let square = u128::from(z) * u128::from(z);
        let high = (square >> 64) as u64;
        let bit = high >> 63;
        z = std::hint::select_unpredictable(bit == 0, (square >> 63) as u64, high);
        fraction = (fraction << 1) | bit;
    }
    ((1 + u64::from(shift)) << 32) - fraction
}

/// Lower wins. Cost is at most 64 * 2^32, so both products fit even for u16::MAX.
/// On a tie preserve the same canonical order across endpoint permutations.
pub(crate) fn compare(a_cost: u64, a: &Endpoint, b_cost: u64, b: &Endpoint) -> Ordering {
    let left = a_cost * u64::from(b.weight.max(1));
    let right = b_cost * u64::from(a.weight.max(1));
    left.cmp(&right)
        .then_with(|| a.identity().cmp(&b.identity()))
}
