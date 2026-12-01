use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const FAMILY_CACHE_TTL: Duration = Duration::from_secs(120);
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const PROBE_RACE_TIMEOUT: Duration = Duration::from_millis(1600);

static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
static FAMILY_CACHE: OnceLock<Mutex<HashMap<String, (bool, Instant)>>> = OnceLock::new();

/// Shared HTTP client with env-proxy support and dual-stack IPv4 fallback.
pub fn http_agent() -> &'static ureq::Agent {
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .try_proxy_from_env(true)
            .resolver(HappyEyeballsResolver)
            .build()
    })
}

fn family_cache() -> &'static Mutex<HashMap<String, (bool, Instant)>> {
    FAMILY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn prioritize_addrs(addrs: Vec<SocketAddr>, prefer_v6: bool) -> Vec<SocketAddr> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in addrs {
        if addr.is_ipv6() {
            v6.push(addr);
        } else {
            v4.push(addr);
        }
    }
    if prefer_v6 {
        v6.extend(v4);
        v6
    } else {
        v4.extend(v6);
        v4
    }
}

struct HappyEyeballsResolver;

impl ureq::Resolver for HappyEyeballsResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let addrs: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
        if addrs.len() <= 1 || addrs.iter().any(|a| a.ip().is_loopback()) {
            return Ok(addrs);
        }
        let first_v4 = addrs.iter().copied().find(|a| a.is_ipv4());
        let first_v6 = addrs.iter().copied().find(|a| a.is_ipv6());
        let (Some(v4_addr), Some(v6_addr)) = (first_v4, first_v6) else {
            return Ok(addrs);
        };

        let now = Instant::now();
        if let Ok(guard) = family_cache().lock() {
            if let Some(&(prefer_v6, cached_at)) = guard.get(netloc) {
                if now.duration_since(cached_at) < FAMILY_CACHE_TTL {
                    return Ok(prioritize_addrs(addrs, prefer_v6));
                }
            }
        }

        // Race one TCP handshake per address family so unreachable IPv6 routes fail over
        // cleanly to IPv4 instead of stalling inside sequential connect timeouts.
        let (tx, rx) = mpsc::channel();
        let tx4 = tx.clone();
        std::thread::spawn(move || {
            if TcpStream::connect_timeout(&v4_addr, PROBE_CONNECT_TIMEOUT).is_ok() {
                let _ = tx4.send(false);
            }
        });
        std::thread::spawn(move || {
            if TcpStream::connect_timeout(&v6_addr, PROBE_CONNECT_TIMEOUT).is_ok() {
                let _ = tx.send(true);
            }
        });

        let prefer_v6 = rx.recv_timeout(PROBE_RACE_TIMEOUT).unwrap_or(false);
        if let Ok(mut guard) = family_cache().lock() {
            guard.insert(netloc.to_string(), (prefer_v6, Instant::now()));
        }
        Ok(prioritize_addrs(addrs, prefer_v6))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prioritize_addrs_orders_selected_family_first() {
        let v6: SocketAddr = "[2a06:98c1:310a::1]:443".parse().unwrap();
        let v4: SocketAddr = "172.64.149.20:443".parse().unwrap();
        assert_eq!(prioritize_addrs(vec![v6, v4], false), vec![v4, v6]);
        assert_eq!(prioritize_addrs(vec![v4, v6], true), vec![v6, v4]);
    }

    #[test]
    fn loopback_resolution_preserves_addresses_without_probing() {
        use ureq::Resolver;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let netloc = format!("127.0.0.1:{}", addr.port());
        let resolved = HappyEyeballsResolver.resolve(&netloc).unwrap();
        assert_eq!(resolved, vec![addr]);
    }
}
