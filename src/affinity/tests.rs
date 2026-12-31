use super::*;

fn point(host: &str, port: u16, weight: u16) -> Endpoint {
    Endpoint {
        host: host.into(),
        port,
        weight,
        ..Default::default()
    }
}

fn service() -> Service {
    Service {
        id: "stable".into(),
        protocol: "http".into(),
        ..Default::default()
    }
}

fn ip(input: &str) -> Key {
    Key::client_ip("orders", input.parse().unwrap())
}

#[test]
fn v1_routing_vectors_are_stable_across_releases() {
    let s = service();
    let nodes = [
        point("a.example.org", 8080, 1),
        point("b.example.org", 8080, 3),
        point("a.example.org", 8081, 1),
    ];
    let tags = nodes.each_ref().map(|e| EndpointTag::new(&s, e));
    // Computed independently from the v1 framing and fixed-point rules.
    assert_eq!(
        hex::encode(tags[0].0),
        "9b439f1f7df531886af0f42b8fd9db4954dbea0d3ff7250735838ade81d33992"
    );
    for (peer, bucket, costs) in [
        ("192.0.2.1", 52, [2924953049, 9798102348, 800072558]),
        ("192.0.2.3", 73, [3723800944, 5125054744, 213914960]),
        ("192.0.2.5", 0, [10659231515, 3735455424, 1399114162]),
        ("192.0.2.9", 11, [4664397315, 4141949002, 6780017793]),
        ("2001:db8::7", 50, [1828438162, 1267640376, 3036324392]),
    ] {
        let key = ip(peer);
        assert_eq!(key.bucket(), bucket, "{peer}");
        assert_eq!(tags.map(|t| key.cost(&t)), costs, "{peer}");
    }
    let key = Key::consumer("orders", "users", "orchid");
    assert_eq!(
        tags.map(|t| key.cost(&t)),
        [589688424, 3817747411, 64706718]
    );
}

#[test]
fn identity_is_canonical_and_field_boundaries_are_unambiguous() {
    assert_eq!(ip("::ffff:192.0.2.1").0, ip("192.0.2.1").0);
    assert_ne!(
        ip("192.0.2.1").0,
        Key::client_ip("returns", "192.0.2.1".parse().unwrap()).0
    );
    let caller = Key::consumer("orders", "users", "orchid");
    for other in [
        Key::consumer("order", "susers", "orchid"),
        Key::consumer("orders", "user", "sorchid"),
        Key::consumer("orders", "users", "aloe"),
        ip("192.0.2.1"),
    ] {
        assert_ne!(other.0, caller.0);
    }

    let mut s = service();
    let mut e = point("A.EXAMPLE.ORG", 8080, 1);
    let original = EndpointTag::new(&s, &e);
    e.host.make_ascii_lowercase();
    e.weight = 1000;
    e.backup = true;
    e.drain = true;
    assert_eq!(original.0, EndpointTag::new(&s, &e).0);
    s.protocol = "https".into();
    assert_ne!(original.0, EndpointTag::new(&s, &e).0);
    s.protocol = "http".into();
    s.id = "trial".into();
    assert_ne!(original.0, EndpointTag::new(&s, &e).0);
    assert_eq!(
        EndpointTag::new(&s, &point("2001:db8::1", 80, 1)).0,
        EndpointTag::new(&s, &point("2001:0DB8:0:0:0:0:0:1", 80, 1)).0
    );
}

#[test]
fn fixed_point_cost_matches_the_v1_wide_recurrence() {
    // Keep the original v1 recurrence independent of the production shifts.
    fn reference(x: u64) -> u64 {
        let h = x | 1;
        let shift = h.leading_zeros();
        let mut z = u128::from(h << shift);
        let mut fraction = 0u64;
        for _ in 0..32 {
            let square = (z * z) >> 63;
            let bit = (square >> 64) as u64;
            z = square >> bit;
            fraction = (fraction << 1) | bit;
        }
        ((1 + u64::from(shift)) << 32) - fraction
    }
    let check = |x| assert_eq!(cost(x), reference(x), "input {x:#018x}");

    // Each possible leading-zero count, including both sides of the first
    // normalization decision and the adjacent odd midpoints after x | 1.
    let threshold = (1u128 << 127).isqrt() as u64;
    for shift in 0..64 {
        for normalized in [1u64 << 63, threshold, u64::MAX] {
            let h = normalized >> shift;
            for x in h.saturating_sub(2)..=h.saturating_add(2) {
                check(x);
            }
        }
    }
    // Spread a deterministic sample across the full word for the later bits.
    for n in 0..=u16::MAX {
        check(u64::from(n).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    }
}

#[test]
fn fixed_point_bounds_weight_and_tie_breaking_are_exact() {
    assert_eq!(cost(0), 64u64 << 32);
    assert_eq!(cost(1), cost(0));
    assert_eq!(cost(u64::MAX), 1);
    assert_eq!(cost(1 << 63), 1u64 << 32);
    let a = point("a.example.org", 80, 0);
    let b = point("B.example.org", 80, 1);
    let c = point("a.example.org", 81, 1000);
    assert!(compare(10, &a, 11, &b).is_lt());
    assert!(compare(10, &a, 10, &b).is_lt());
    assert!(compare(10, &b, 10, &a).is_gt());
    assert!(compare(1, &a, 1000, &c).is_lt());
    assert!(compare(1, &a, 999, &c).is_gt());
    assert!(compare(cost(0), &a, cost(0), &c).is_gt());
}

#[test]
fn a_larger_weight_can_only_attract_keys_to_that_endpoint() {
    let s = service();
    let a = point("a.example.org", 8080, 1);
    let mut b = point("b.example.org", 8080, 1);
    let ta = EndpointTag::new(&s, &a);
    let tb = EndpointTag::new(&s, &b);
    let mut gained = false;
    for n in 0u32..256 {
        let key = Key::client_ip("orders", IpAddr::V4(n.into()));
        let (ac, bc) = (key.cost(&ta), key.cost(&tb));
        b.weight = 1;
        let before = compare(bc, &b, ac, &a).is_lt();
        b.weight = 3;
        let after = compare(bc, &b, ac, &a).is_lt();
        assert!(!before || after);
        gained |= !before && after;
    }
    assert!(gained);
}
