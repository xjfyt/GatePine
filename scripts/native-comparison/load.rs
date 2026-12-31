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
        "client" => measure(Window {
            addr,
            stats,
            size,
            concurrency: args[5].parse().unwrap(),
            warm: Duration::from_millis(args[6].parse().unwrap()),
            span: Duration::from_millis(args[7].parse().unwrap()),
        }),
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
