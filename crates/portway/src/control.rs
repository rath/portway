//! The router a running forwarder serves, and the one way it is replaced.
//!
//! SIGHUP in daemon mode and the web console's reload button both end up in
//! [`reload`], so the two cannot drift apart: the same file is reread with the
//! same command-line overrides, the new upstreams inherit the old origin
//! state and are negotiated before any request is routed to them. The prices
//! a dashboard bills against are published by the same reload, because a
//! console that kept the ones it started with would price a route the file no
//! longer names — or refuse to price one it just added.
use std::sync::Arc;

use portway_core::{Receiver, Router};
use tokio::sync::{Mutex, RwLock};

use crate::cli::Args;
use crate::config::{Config, Prices};

/// What the listener reads on every request; swapped whole on a reload.
pub type RouterCell = Arc<RwLock<Routing>>;

/// A request must use one configuration from decoding through routing.
#[derive(Clone)]
pub struct Routing {
    pub router: Arc<Router>,
    pub receiver: Option<Arc<Receiver>>,
}

/// What a dashboard reads when it turns tokens into money. Swapped whole, by
/// the same reload that swaps the router.
pub type PricesCell = Arc<RwLock<Arc<Prices>>>;

pub fn cell(router: &Arc<Router>, receiver: Option<Arc<Receiver>>) -> RouterCell {
    Arc::new(RwLock::new(Routing {
        router: Arc::clone(router),
        receiver,
    }))
}

pub fn prices(prices: &Prices) -> PricesCell {
    Arc::new(RwLock::new(Arc::new(prices.clone())))
}

/// The router requests are routed to right now.
pub async fn current(cell: &RouterCell) -> Routing {
    cell.read().await.clone()
}

/// The prices a request is billed against right now.
pub async fn current_prices(cell: &PricesCell) -> Arc<Prices> {
    Arc::clone(&*cell.read().await)
}

/// Rebuild the router from the configuration and publish it, returning the
/// number of routes. On an error the running router is left untouched.
/// Reloads are serialized, so two that overlap cannot publish out of order.
pub async fn reload(
    args: &Args,
    cell: &RouterCell,
    prices: &PricesCell,
    aliases: &crate::aliases::Shared,
) -> Result<usize, String> {
    static RELOADING: Mutex<()> = Mutex::const_new(());
    let _one_at_a_time = RELOADING.lock().await;
    let config = Config::load(args)?;
    let next = config.router(args.mode)?;
    let previous = current(cell).await;
    let receiver = previous
        .receiver
        .map(|decoder| decoder.reconfigured(config.receiver))
        .transpose()?;
    next.inherit_origin_state(&previous.router);
    next.negotiate_all().await;
    let routes = next.routes().len();
    // Take both locks before changing anything, even if the caller cancels
    // while waiting for a reader.
    let mut routing = cell.write().await;
    let mut prices = prices.write().await;
    *prices = Arc::new(config.prices);
    aliases.set(config.model_aliases);
    *routing = Routing {
        router: next,
        receiver,
    };
    Ok(routes)
}
