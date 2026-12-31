use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode, header::RETRY_AFTER},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::http::ApiError;

const WINDOW: Duration = Duration::from_secs(60);

/// Protects free-tier LLM quotas and a small server: requests per client address over the last
/// minute. Addresses stay in memory, and only for that minute.
#[derive(Clone)]
pub struct Throttle {
    limit: usize,
    trust_proxy: bool,
    clients: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl Throttle {
    pub fn new(limit: usize, trust_proxy: bool) -> Self {
        Self { limit, trust_proxy, clients: Arc::default() }
    }

    /// Counts a request, or says how long to wait when the client made too many.
    fn hit(&self, client: &str, now: Instant) -> Result<(), Duration> {
        // A panic while holding the lock can't leave the map half-written.
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        clients.retain(|_, hits| {
            while hits.front().is_some_and(|hit| now.duration_since(*hit) >= WINDOW) {
                hits.pop_front();
            }
            !hits.is_empty()
        });
        let hits = clients.entry(client.to_owned()).or_default();
        if let Some(oldest) = hits.front().filter(|_| hits.len() >= self.limit) {
            return Err(WINDOW - now.duration_since(*oldest));
        }
        hits.push_back(now);
        Ok(())
    }

    fn client(&self, headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
        // The last address is the one our proxy added: the client can write the others.
        let forwarded = || {
            let last = headers.get_all("x-forwarded-for").iter().next_back()?.to_str().ok()?;
            last.rsplit(',').next().map(str::trim).filter(|address| !address.is_empty()).map(str::to_owned)
        };
        let forwarded = if self.trust_proxy { forwarded() } else { None };
        forwarded.or_else(|| peer.map(|peer| peer.ip().to_string())).unwrap_or_default()
    }
}

pub async fn limit(State(throttle): State<Throttle>, request: Request, next: Next) -> Response {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|info| info.0);
    match throttle.hit(&throttle.client(request.headers(), peer), Instant::now()) {
        Ok(()) => next.run(request).await,
        Err(wait) => {
            let seconds = wait.as_secs() + 1;
            let error = ApiError::new(StatusCode::TOO_MANY_REQUESTS, "Too many requests: try again in a minute");
            ([(RETRY_AFTER, seconds.to_string())], error).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_limit_per_client_and_minute() {
        let throttle = Throttle::new(2, false);
        let start = Instant::now();

        assert!(throttle.hit("a", start).is_ok());
        assert!(throttle.hit("a", start + Duration::from_secs(20)).is_ok());
        assert_eq!(throttle.hit("a", start + Duration::from_secs(30)), Err(Duration::from_secs(30)));
        assert!(throttle.hit("b", start + Duration::from_secs(30)).is_ok());
        assert!(throttle.hit("a", start + WINDOW).is_ok());
    }

    #[test]
    fn forgets_clients_after_the_minute() {
        let throttle = Throttle::new(2, false);
        let start = Instant::now();
        throttle.hit("a", start).unwrap();
        throttle.hit("b", start + WINDOW).unwrap();

        assert_eq!(throttle.clients.lock().unwrap().keys().collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn trusts_only_the_address_the_proxy_added() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "6.6.6.6, 10.0.0.7".parse().unwrap());
        let peer = Some(SocketAddr::from(([172, 18, 0, 1], 4000)));

        assert_eq!(Throttle::new(1, true).client(&headers, peer), "10.0.0.7");
        assert_eq!(Throttle::new(1, false).client(&headers, peer), "172.18.0.1");
        assert_eq!(Throttle::new(1, true).client(&HeaderMap::new(), peer), "172.18.0.1");
    }
}
