//! The client and server over a transport the application runs itself: an in-memory link
//! stands in for it, dialed through `custom::Dialer` and accepted with `custom::accept`.

use std::time::Duration;

use moq_net::transport::memory;
use moq_tokio::{Transport, connection::Phase, custom, server::Request};

const WAIT: Duration = Duration::from_secs(10);

fn version() -> moq_net::Version {
	"moq-lite-07".parse().expect("a known version")
}

/// A client offering [`version`] whose `mem://` URLs go to the returned dials.
fn client() -> (moq_tokio::Client, custom::Dials) {
	let mut config = moq_tokio::connect::Config::default();
	config.version = vec![version()];
	let (dialer, dials) = custom::Dialer::new();
	let client = config
		.init(Default::default())
		.expect("init client")
		.with_dialer("mem", dialer);
	(client, dials)
}

/// Answers every dial with a fresh in-memory link, and hands the requests read on its far end
/// to the returned channel, with the URL that was dialed.
fn serve(mut dials: custom::Dials) -> tokio::sync::mpsc::UnboundedReceiver<(url::Url, Request)> {
	let (requests, received) = tokio::sync::mpsc::unbounded_channel();
	tokio::spawn(async move {
		let admission = moq_tokio::server::Admission::default();
		while let Some(dial) = dials.next().await {
			let mut config = memory::Config::default();
			// The link negotiates the client's first choice, as an ALPN would.
			config.protocol = dial.versions().alpns().first().map(|alpn| alpn.to_string());
			let (near, far) = memory::pair(config);
			let url = dial.url().clone();
			dial.connect(near);
			let server = moq_net::Server::new().with_versions(version().into());
			let options = custom::Options::new(server, admission.enter().expect("admission open"));
			let requests = requests.clone();
			tokio::spawn(async move {
				if let Ok(request) = custom::accept(far, options).await {
					let _ = requests.send((url, request));
				}
			});
		}
	});
	received
}

/// A dial reaches the application with its URL, the server reads the path and query from SETUP,
/// and the connection redials through the application once the session drops.
#[tokio::test]
async fn dials_accepts_and_redials_through_the_application() {
	let (client, dials) = client();
	let mut requests = serve(dials);
	let connecting = client.connect("mem://peer/room?token=abc".parse::<url::Url>().unwrap());

	let (url, request) = kio::clock::timeout(WAIT, requests.recv()).await.unwrap().unwrap();
	assert_eq!(url.as_str(), "mem://peer/room?token=abc");
	assert_eq!(request.transport(), Transport::Custom);
	assert_eq!(request.url(), None);
	assert_eq!(request.path(), "/room");
	assert_eq!(request.query(), Some("token=abc"));
	let first = request.ok().await.expect("accept");

	let connection = kio::clock::timeout(WAIT, connecting).await.unwrap().expect("connected");
	assert_eq!(connection.transport(), Some(Transport::Custom));
	assert_eq!(connection.connects(), 1);
	assert!(matches!(
		connection.monitor().state().phase,
		Phase::Connected {
			transport: Transport::Custom,
			..
		}
	));

	drop(first);
	let (_, request) = kio::clock::timeout(WAIT, requests.recv())
		.await
		.expect("redialed")
		.unwrap();
	let _second = request.ok().await.expect("accept again");
	let monitor = connection.monitor();
	let mut seen = monitor.state();
	while seen.connects < 2 || !matches!(seen.phase, Phase::Connected { .. }) {
		seen = kio::clock::timeout(WAIT, monitor.state_changed(seen.revision))
			.await
			.expect("reconnected")
			.expect("still running");
	}
}

/// A server's refusal reaches the client with its code, and the first dial is not retried.
#[tokio::test]
async fn a_refusal_reaches_the_client() {
	let (client, dials) = client();
	let mut requests = serve(dials);
	let connecting = client.connect("mem://peer/room".parse::<url::Url>().unwrap());

	let (_, request) = kio::clock::timeout(WAIT, requests.recv()).await.unwrap().unwrap();
	request.reject(moq_net::SessionError::Unauthorized);

	let err = kio::clock::timeout(WAIT, connecting)
		.await
		.unwrap()
		.expect_err("refused");
	assert!(
		matches!(
			err,
			moq_tokio::Error::MoqNet(moq_net::Error::Session(moq_net::SessionError::Unauthorized))
		),
		"{err:?}"
	);
	assert!(requests.try_recv().is_err(), "a refused first dial was retried");
}

/// An application that cannot reach the peer says why, and the dial fails with it.
#[tokio::test]
async fn a_refused_dial_fails_the_connect() {
	let (client, mut dials) = client();
	tokio::spawn(async move {
		while let Some(dial) = dials.next().await {
			dial.refuse(std::io::ErrorKind::HostUnreachable.into());
		}
	});
	let err = kio::clock::timeout(WAIT, client.connect("mem://peer/".parse::<url::Url>().unwrap()))
		.await
		.unwrap()
		.expect_err("unreachable");
	assert!(
		matches!(&err, moq_tokio::Error::Io(io) if io.kind() == std::io::ErrorKind::HostUnreachable),
		"{err:?}"
	);
}

/// Without anyone answering dials, a scheme handed to the application reaches nothing, and
/// says so as an address no transport of this client can dial, which is never retried.
#[tokio::test]
async fn a_dropped_dials_refuses_at_once() {
	let (client, dials) = client();
	drop(dials);
	let url = "mem://peer/".parse::<url::Url>().unwrap();
	assert!(client.dialable(&url).is_err());
	let err = kio::clock::timeout(WAIT, client.connect(url))
		.await
		.unwrap()
		.expect_err("nobody answers");
	assert!(
		matches!(&err, moq_tokio::Error::Undialable { scheme, .. } if scheme == "mem"),
		"{err:?}"
	);
}
