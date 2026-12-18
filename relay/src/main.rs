//! `vdr-relay`: moq-relay with a peer-to-peer listener. See the library's docs.

use std::time::Duration;

use moq_relay::Relay;
use vdr_relay::{Listener, cli};

/// How long closing the endpoint may take once the relay has drained: it tells each
/// peer, and a peer that is gone does not answer.
const CLOSE_WITHIN: Duration = Duration::from_secs(3);

/// How long to wait before saying the relay cannot yet be found by its id.
const ONLINE_WITHIN: Duration = Duration::from_secs(30);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // As upstream's binary does: the relay's TLS, QUIC and HTTP clients take the process
    // provider and choose none themselves.
    moq_tokio::crypto::install_default();

    let (config, p2p) = match cli::parse(std::env::args_os())? {
        cli::Parsed::Run(config, p2p) => (*config, p2p),
        cli::Parsed::Answer(answer) => {
            print!("{answer}");
            return Ok(());
        }
    };
    config.log.init()?;

    let relay = Relay::load(config).await?;
    let listener = match p2p.options() {
        Some(options) => Some(Listener::bind(&relay, options).await?),
        None => None,
    };
    let endpoint = listener.as_ref().map(|listener| listener.endpoint().clone());
    if let Some(listener) = listener {
        // Public, like a host name, and what an `iroh://<id>/<room>` link names. On
        // stdout, so a script can read it; the log says where the relay listens.
        println!("peer-to-peer id {}", listener.id());
        tracing::info!(id = %listener.id().short(), kind = "p2p", "listening");
        // A dial by id alone finds the relay only once a rendezvous server holds a
        // connection for it; until then only peers given its address reach it.
        if !p2p.local {
            let reachable = listener.endpoint().clone();
            tokio::spawn(async move {
                match tokio::time::timeout(ONLINE_WITHIN, reachable.online()).await {
                    Ok(()) => tracing::info!("reachable by its peer-to-peer id"),
                    Err(_) => tracing::warn!("not reachable by its peer-to-peer id after {ONLINE_WITHIN:?}; still trying"),
                }
            });
        }
        let ready = relay.ready();
        tokio::spawn(async move {
            if ready.wait().await.is_ok() {
                listener.serve().await
            }
        });
    }

    let result = relay.run().await;
    if let Some(endpoint) = endpoint {
        let _ = tokio::time::timeout(CLOSE_WITHIN, endpoint.close()).await;
    }
    result
}
