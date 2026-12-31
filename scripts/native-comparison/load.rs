//! Standalone rustc fixture. Each lane has one blocking HTTP/1.1 request in flight.
//! This only understands this benchmark's fixed Content-Length wire format.
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST: &[u8] =
    b"GET /echo?probe=1 HTTP/1.1\r\nHost: bench.test\r\nConnection: keep-alive\r\n\r\n";
const BAD: &[u8] = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

fn payload(size: usize) -> Vec<u8> {
    assert!((1..=1_048_576).contains(&size));
    b"pong".iter().copied().cycle().take(size).collect()
}

fn line<'a>(io: &mut impl BufRead, buf: &'a mut Vec<u8>) -> io::Result<&'a [u8]> {
    buf.clear();
    io.take(8192).read_until(b'\n', buf)?;
    buf.strip_suffix(b"\r\n")
        .ok_or(io::ErrorKind::InvalidData.into())
}

fn serve_one(socket: TcpStream, response: &[u8]) -> io::Result<()> {
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(Duration::from_secs(65)))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let mut io = BufReader::new(socket);
    let mut buf = Vec::with_capacity(128);
    'requests: loop {
        let mut valid = line(&mut io, &mut buf)? == b"GET /echo?probe=1 HTTP/1.1";
        let mut hosts = 0;
        for _ in 0..128 {
            let field = line(&mut io, &mut buf)?;
            if field.is_empty() {
                if valid && hosts == 1 {
                    io.get_mut().write_all(response)?;
                    continue 'requests;
                }
                return io.get_mut().write_all(BAD);
            }
            let mut parts = field.splitn(2, |b| *b == b':');
            let name = parts.next().unwrap();
            let value = parts.next().unwrap_or_default().trim_ascii();
            if name.eq_ignore_ascii_case(b"host") {
                hosts += 1;
                valid &= value == b"bench.test";
            }
            valid &= !name.eq_ignore_ascii_case(b"transfer-encoding")
                && (!name.eq_ignore_ascii_case(b"content-length") || value == b"0");
        }
        return io.get_mut().write_all(BAD);
    }
}

fn origin(socket: TcpListener, stats: TcpListener, size: usize) -> io::Result<()> {
    static OPENED: AtomicU64 = AtomicU64::new(0);
    // Control reads use a separate listener so they never change the counter.
    thread::spawn(move || {
        for mut conn in stats.incoming().flatten() {
            let _ = conn.write_all(&OPENED.load(Relaxed).to_be_bytes());
        }
    });
    let mut wire =
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {size}\r\n\r\n")
            .into_bytes();
    wire.extend(payload(size));
    let wire = Arc::new(wire);
    for incoming in socket.incoming() {
        let conn = incoming?;
        OPENED.fetch_add(1, Relaxed);
        let shared = wire.clone();
        thread::spawn(move || {
            let _ = serve_one(conn, &shared);
        });
    }
    Ok(())
}

fn opened(stats: SocketAddr) -> io::Result<u64> {
    let mut conn = TcpStream::connect_timeout(&stats, TIMEOUT)?;
    conn.set_read_timeout(Some(TIMEOUT))?;
    let mut buf = [0; 8];
    conn.read_exact(&mut buf)?;
    Ok(u64::from_be_bytes(buf))
}

struct Lane {
    addr: SocketAddr,
    stream: Option<BufReader<TcpStream>>,
    line: Vec<u8>,
    body: Vec<u8>,
    connections: u64,
}

impl Lane {
    fn new(addr: SocketAddr, size: usize) -> Self {
        Self {
            addr,
            stream: None,
            line: Vec::with_capacity(128),
            body: vec![0; size],
            connections: 0,
        }
    }

    fn request(&mut self, expected: &[u8]) -> io::Result<()> {
        if self.stream.is_none() {
            let socket = TcpStream::connect_timeout(&self.addr, TIMEOUT)?;
            socket.set_nodelay(true)?;
            socket.set_read_timeout(Some(TIMEOUT))?;
            socket.set_write_timeout(Some(TIMEOUT))?;
            self.stream = Some(BufReader::new(socket));
            self.connections += 1;
        }
        let io = self.stream.as_mut().unwrap();
        io.get_mut().write_all(REQUEST)?;
        if line(io, &mut self.line)? != b"HTTP/1.1 200 OK" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut length = None;
        let mut close = false;
        for _ in 0..128 {
            let field = line(io, &mut self.line)?;
            if field.is_empty() {
                if length != Some(expected.len()) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                io.read_exact(&mut self.body)?;
                if self.body != expected {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if close {
                    self.stream = None;
                }
                return Ok(());
            }
            let mut parts = field.splitn(2, |b| *b == b':');
            let name = parts.next().unwrap();
            let value = parts.next().unwrap_or_default().trim_ascii();
            if name.eq_ignore_ascii_case(b"content-length") {
                if length.is_some() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                length = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse::<usize>().ok())
                        .ok_or(io::ErrorKind::InvalidData)?,
                );
            } else if name.eq_ignore_ascii_case(b"connection") {
                close = value.eq_ignore_ascii_case(b"close");
            } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Err(io::ErrorKind::InvalidData.into())
    }

    fn run(&mut self, until: Instant, expected: &[u8], totals: &mut Counts) {
        loop {
            let start = Instant::now();
            if start >= until {
                break;
            }
            match self.request(expected) {
                Ok(()) => {
                    let elapsed = start.elapsed().as_micros() as usize;
                    let bin = if elapsed < 10_000 {
                        elapsed
                    } else {
                        10_000 + (elapsed - 10_000) / 1000
                    };
                    totals.latency[bin.min(BINS - 1)] += 1;
                    totals.success += 1;
                }
                Err(err) => {
                    self.stream = None;
                    if err.kind() == io::ErrorKind::InvalidData {
                        totals.invalid += 1;
                    } else {
                        totals.io_errors += 1;
                    }
                    // Bound connection churn if a fixture is unhealthy. Never replay a failed GET.
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        totals.connections = self.connections;
        self.connections = 0;
    }
}

const BINS: usize = 16_000;
#[derive(Default)]
struct Counts {
    success: u64,
    io_errors: u64,
    invalid: u64,
    connections: u64,
    latency: Vec<u64>,
}

impl Counts {
    fn new() -> Self {
        Self {
            latency: vec![0; BINS],
            ..Self::default()
        }
    }
    fn errors(&self) -> u64 {
        self.io_errors + self.invalid
    }
    fn merge(&mut self, part: Self) {
        self.success += part.success;
        self.invalid += part.invalid;
        self.io_errors += part.io_errors;
        self.connections += part.connections;
        for (to, from) in self.latency.iter_mut().zip(part.latency) {
            *to += from
        }
    }
    fn quantile(&self, p: u64) -> String {
        let mut rank = (self.success * p).div_ceil(100);
        if rank == 0 {
            return "null".into();
        }
        for (n, count) in self.latency.iter().enumerate() {
            if rank <= *count {
                let us = if n < 10_000 {
                    n + 1
                } else {
                    10_000 + (n - 9999) * 1000
                };
                return format!("{:.3}", us as f64 / 1000.);
            }
            rank -= count;
        }
        unreachable!()
    }
}

struct Window {
    addr: SocketAddr,
    stats: SocketAddr,
    size: usize,
    concurrency: usize,
    warm: Duration,
    span: Duration,
}

// The open-loop schedule is independent of completions. Represent the backlog
// by a slot index, never by a queue of allocated requests.
const MAX_LAG: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct Schedule {
    start: Instant,
    span: Duration,
    rate: u64,
}

impl Schedule {
    fn count(&self) -> u64 {
        (self.rate * self.span.as_millis() as u64).div_ceil(1000)
    }
    fn due(&self, slot: u64) -> Instant {
        self.start + Duration::from_nanos(slot * 1_000_000_000 / self.rate)
    }
}

// Fixed mode is limited to 20,000 arrivals/s × 30 s. Keep exact microseconds
// until all requests drain so outliers need no clipping or hot-path sorting.
#[derive(Default)]
struct Fixed {
    connections: u64,
    missed: u64,
    io_errors: u64,
    invalid: u64,
    last: Option<Instant>,
    lag: Vec<u64>,
    wire: Vec<u64>,
    scheduled: Vec<u64>,
}

fn micros(duration: Duration) -> u64 {
    duration.as_nanos().div_ceil(1000) as u64
}

fn sleep_until(due: Instant) {
    if let Some(wait) = due.checked_duration_since(Instant::now()) {
        thread::sleep(wait);
    }
}

fn percentiles(samples: &mut [u64]) -> String {
    samples.sort_unstable();
    let p = |percent: usize| {
        if samples.is_empty() {
            return "null".to_owned();
        }
        let index = (samples.len() * percent).div_ceil(100) - 1;
        format!("{:.3}", samples[index] as f64 / 1000.)
    };
    format!(r#"{{"p50":{},"p95":{},"p99":{}}}"#, p(50), p(95), p(99))
}

impl Fixed {
    fn admit(&mut self, due: Instant, start: Instant) -> bool {
        let late = start.duration_since(due) > MAX_LAG;
        self.missed += u64::from(late);
        !late
    }
    fn errors(&self) -> u64 {
        self.missed + self.io_errors + self.invalid
    }
    fn elapsed(&self, plan: Schedule) -> Duration {
        plan.span
            .max(self.last.unwrap_or(plan.start).duration_since(plan.start))
    }
    fn merge(&mut self, part: Self) {
        self.connections += part.connections;
        self.missed += part.missed;
        self.io_errors += part.io_errors;
        self.invalid += part.invalid;
        self.last = self.last.max(part.last);
        self.lag.extend(part.lag);
        self.wire.extend(part.wire);
        self.scheduled.extend(part.scheduled);
    }
}

impl Lane {
    fn paced(&mut self, body: &[u8], plan: Schedule, first: u64, next: &AtomicU64) -> Fixed {
        let mut row = Fixed::default();
        let mut slot = first;
        while slot < plan.count() {
            let due = plan.due(slot);
            sleep_until(due);
            let start = Instant::now();
            if row.admit(due, start) {
                let reply = self.request(body);
                let end = Instant::now();
                row.last = Some(end);
                row.lag.push(micros(start.duration_since(due)));
                match reply {
                    Ok(()) => {
                        row.wire.push(micros(end.duration_since(start)));
                        row.scheduled.push(micros(end.duration_since(due)));
                    }
                    Err(err) => {
                        self.stream = None;
                        if err.kind() == io::ErrorKind::InvalidData {
                            row.invalid += 1;
                        } else {
                            row.io_errors += 1;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
            slot = next.fetch_add(1, Relaxed);
        }
        row.connections = std::mem::take(&mut self.connections);
        row
    }
}

fn measure_fixed(w: Window, rate: u64) -> io::Result<()> {
    assert!((1..=64).contains(&w.concurrency) && (100..=20_000).contains(&rate));
    assert!((100..=30_000).contains(&w.span.as_millis()));
    assert!((100..=10_000).contains(&w.warm.as_millis()));
    let body = Arc::new(payload(w.size));
    let ready = Arc::new(Barrier::new(w.concurrency + 1));
    let mut lanes = Vec::new();
    let n = w.concurrency as u64;
    let warm_next = Arc::new(AtomicU64::new(n));
    let run_next = Arc::new(AtomicU64::new(n));
    for first in 0..n {
        let (tx, rx) = mpsc::channel();
        let body = body.clone();
        let ready = ready.clone();
        let warm_next = warm_next.clone();
        let run_next = run_next.clone();
        let handle = thread::spawn(move || {
            let mut lane = Lane::new(w.addr, body.len());
            ready.wait();
            let warm = lane.paced(&body, rx.recv().unwrap(), first, &warm_next);
            ready.wait();
            let row = lane.paced(&body, rx.recv().unwrap(), first, &run_next);
            (warm, row)
        });
        lanes.push((tx, handle));
    }
    let begin = |span| {
        let plan = Schedule {
            start: Instant::now() + Duration::from_millis(20),
            span,
            rate,
        };
        assert!(plan.count() >= n);
        for (tx, _) in &lanes {
            tx.send(plan).unwrap();
        }
        sleep_until(plan.start + plan.span);
        plan
    };
    ready.wait();
    let warm = begin(w.warm);
    ready.wait();
    let before = opened(w.stats)?;
    let plan = begin(w.span);
    let mut preheat = Fixed::default();
    let mut row = Fixed::default();
    for (_, thread) in lanes {
        let (pre, part) = thread.join().unwrap();
        preheat.merge(pre);
        row.merge(part);
    }
    let after = opened(w.stats)?;
    for (counts, scheduled) in [(&preheat, warm), (&row, plan)] {
        assert_eq!(counts.wire.len() as u64 + counts.errors(), scheduled.count());
        assert_eq!(counts.lag.len() as u64 + counts.missed, scheduled.count());
    }
    let seconds = row.elapsed(plan).as_secs_f64();
    let rps = row.wire.len() as f64 / seconds;
    println!(
        concat!(
            r#"{{"requests":{},"dispatched":{},"notDispatched":{},"errors":{},"ioErrors":{},"incorrectReplies":{},"#,
            r#""warmupSuccess":{},"warmupErrors":{},"warmupNotDispatched":{},"warmupIoErrors":{},"warmupIncorrectReplies":{},"warmupMs":{:.6},"#,
            r#""clientConnectionsAdded":{},"originConnectionsAdded":{},"ms":{:.6},"rps":{:.3},"bodyMiBps":{:.4},"#,
            r#""latencyMs":{},"scheduledLatencyMs":{},"dispatchLagMs":{}}}"#
        ),
        plan.count(),
        row.lag.len(),
        row.missed,
        row.errors(),
        row.io_errors,
        row.invalid,
        preheat.wire.len(),
        preheat.errors(),
        preheat.missed,
        preheat.io_errors,
        preheat.invalid,
        preheat.elapsed(warm).as_secs_f64() * 1000.,
        row.connections,
        after - before,
        seconds * 1000.,
        rps,
        rps * w.size as f64 / 1048576.,
        percentiles(&mut row.wire),
        percentiles(&mut row.scheduled),
        percentiles(&mut row.lag)
    );
    Ok(())
}

fn measure(w: Window) -> io::Result<()> {
    assert!((1..=64).contains(&w.concurrency));
    let body = Arc::new(payload(w.size));
    let ready = Arc::new(Barrier::new(w.concurrency + 1));
    let mut lanes = Vec::new();
    for _ in 0..w.concurrency {
        let (tx, rx) = mpsc::channel();
        let body = body.clone();
        let ready = ready.clone();
        let handle = thread::spawn(move || {
            let mut lane = Lane::new(w.addr, body.len());
            let mut warm = Counts::new();
            let mut counts = Counts::new();
            lane.run(Instant::now() + w.warm, &body, &mut warm);
            ready.wait();
            let end = rx.recv().unwrap();
            lane.run(end, &body, &mut counts);
            (Instant::now(), warm, counts)
        });
        lanes.push((tx, handle));
    }
    ready.wait();
    let before = opened(w.stats)?;
    let start = Instant::now();
    for (sender, _) in &lanes {
        sender.send(start + w.span).unwrap();
    }
    let mut finish = start;
    let mut result = Counts::new();
    let mut preheat = Counts::new();
    for (_, h) in lanes {
        let (end, warm, counts) = h.join().unwrap();
        finish = finish.max(end);
        result.merge(counts);
        preheat.merge(warm);
    }
    let after = opened(w.stats)?;
    let seconds = finish.duration_since(start).as_secs_f64();
    let rate = result.success as f64 / seconds;
    println!(
        concat!(
            r#"{{"requests":{},"errors":{},"ioErrors":{},"incorrectReplies":{},"warmupErrors":{},"warmupSuccess":{},"#,
            r#""clientConnectionsAdded":{},"originConnectionsAdded":{},"ms":{:.3},"rps":{:.3},"bodyMiBps":{:.4},"#,
            r#""latencyMs":{{"p50":{},"p95":{},"p99":{}}}}}"#
        ),
        result.success + result.errors(),
        result.errors(),
        result.io_errors,
        result.invalid,
        preheat.errors(),
        preheat.success,
        result.connections,
        after - before,
        seconds * 1000.,
        rate,
        rate * w.size as f64 / 1048576.,
        result.quantile(50),
        result.quantile(95),
        result.quantile(99)
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    let addr: SocketAddr = args[2].parse().unwrap();
    let stats: SocketAddr = args[3].parse().unwrap();
    let size = args[4].parse().unwrap();
    match args[1].as_str() {
        "origin" => origin(TcpListener::bind(addr)?, TcpListener::bind(stats)?, size),
        "client" => {
            let w = Window {
                addr,
                stats,
                size,
                concurrency: args[5].parse().unwrap(),
                warm: Duration::from_millis(args[6].parse().unwrap()),
                span: Duration::from_millis(args[7].parse().unwrap()),
            };
            match args.get(8) {
                Some(rate) => measure_fixed(w, rate.parse().unwrap()),
                None => measure(w),
            }
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_schedule_uses_global_slots_and_never_rounds_down_the_last_arrival() {
        let start = Instant::now();
        let plan = Schedule {
            start,
            span: Duration::from_millis(101),
            rate: 333,
        };
        assert_eq!(plan.count(), 34);
        assert_eq!(plan.due(0), start);
        assert!(plan.due(33) < start + plan.span);
        assert!(plan.due(34) >= start + plan.span);
        assert_eq!(plan.due(333), start + Duration::from_secs(1));
        let mut row = Fixed::default();
        assert!(row.admit(start, start + MAX_LAG));
        assert!(!row.admit(start, start + MAX_LAG + Duration::from_nanos(1)));
        assert_eq!(row.missed, 1);
        assert_eq!(row.elapsed(plan), plan.span);
        row.last = Some(start + Duration::from_millis(112));
        assert_eq!(row.elapsed(plan), Duration::from_millis(112));
    }

    #[test]
    fn fixed_percentiles_use_exact_ranks_including_empty_and_long_samples() {
        assert_eq!(
            percentiles(&mut []),
            r#"{"p50":null,"p95":null,"p99":null}"#
        );
        let mut samples = vec![1; 100];
        samples[0] = 9_000_002;
        samples[1] = 9_000_001;
        assert_eq!(
            percentiles(&mut samples),
            r#"{"p50":0.001,"p95":0.001,"p99":9000.001}"#
        );
        assert_eq!(micros(Duration::from_nanos(1001)), 2);
    }

    #[test]
    fn verifies_real_responses_and_reuses_connection() {
        for size in [4, 16_384] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let mut response =
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n").into_bytes();
                response.extend(payload(size));
                let (conn, _) = listener.accept().unwrap();
                let _ = serve_one(conn, &response);
            });
            let mut lane = Lane::new(address, size);
            let mut expected = payload(size);
            for _ in 0..3 {
                lane.request(&expected).unwrap();
            }
            assert_eq!(lane.connections, 1);
            expected[size - 1] ^= 1;
            assert_eq!(
                lane.request(&expected).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            drop(lane);
            server.join().unwrap();
        }
    }

    #[test]
    fn counts_errors_without_inventing_success_latency() {
        let mut a = Counts::new();
        a.invalid = 1;
        assert_eq!(a.quantile(99), "null");
        let mut b = Counts::new();
        b.io_errors = 2;
        b.success = 100;
        b.latency[9] = 98;
        b.latency[10_000] = 2;
        a.merge(b);
        assert_eq!(a.errors(), 3);
        assert_eq!(a.quantile(95), "0.010");
        assert_eq!(a.quantile(99), "11.000");
    }
}
