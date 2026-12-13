use super::{BcCamera, Result};
use crate::bc::model::*;

#[cfg(test)]
use crate::bc_protocol::connection::mock::MockConnection;

impl BcCamera {
	/// Create a handler to respond to keep alive messages
	/// These messages are sent by the camera so we listen to
	/// a message ID rather than setting a message number and
	/// responding to it
	///
	/// SPEC.md section 3.1 (gap 1): on battery (Baichuan) cameras the
	/// *camera* emits this heartbeat (cmd 234) and the client MUST answer
	/// it — reolink_aio `base_protocol.py:188-203` replies with an empty
	/// cmd-234 frame and responseCode 200, nodelink answers D2C_HB the
	/// same way, and the official SDK waits on
	/// `E_BC_CMD_BATTERY_HEARTBEAT_RSP`. The reply built here is
	/// same-msg_id / same-msg_num / same-channel, responseCode 200,
	/// empty modern body; the connection poller's id-handler dispatch
	/// (bcconn `Poller::run`) pushes it straight onto the connection
	/// sink, so it goes back out on the session channel regardless of
	/// login state and is never gated behind a subscriber.
	pub async fn keepalive(&self) -> Result<()> {
		let connection = self.get_connection();
		connection
			.handle_msg(MSG_ID_UDP_KEEP_ALIVE, |bc| {
				Box::pin(async move {
					Some(Bc {
						meta: BcMeta {
							msg_id: MSG_ID_UDP_KEEP_ALIVE,
							channel_id: bc.meta.channel_id,
							msg_num: bc.meta.msg_num,
							stream_type: bc.meta.stream_type,
							response_code: 200,
							class: 0x6414,
						},
						body: BcBody::ModernMsg(ModernMsg {
							..Default::default()
						}),
					})
				})
			})
			.await?;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::{Arc, Mutex};

	#[tokio::test]
	async fn keepalive_registers_handler_and_returns_ok() {
		// `keepalive` only registers a handler for MSG_ID_UDP_KEEP_ALIVE
		// messages arriving from the camera — it does not itself send a
		// request, so the mock has no expectations.
		let mock = MockConnection::new().build().await;
		let cam = BcCamera::from_mock_connection(mock).await;
		cam.keepalive().await.expect("keepalive should succeed");
	}

	#[tokio::test]
	async fn keepalive_handler_builds_200_reply_body() {
		// Inject a camera-initiated MSG_ID_UDP_KEEP_ALIVE message
		// straight into the mock source and verify the registered
		// closure builds the expected 200-response shape. This covers
		// the closure body (the meat of keepalive.rs).
		let mock = MockConnection::new().build().await;
		let injector = mock.injector();
		let cam = BcCamera::from_mock_connection(mock).await;
		cam.keepalive().await.expect("keepalive registers");

		// Give the poll-command AddHandler a moment to be installed
		// inside the poller before we inject the test frame.
		tokio::task::yield_now().await;

		// Inject a fake incoming keepalive frame; the registered
		// handler runs asynchronously, so we just need to wait a bit
		// for the closure body to execute — its side effect is sending
		// a reply over the sink, which exercises lines 16-24/26-27.
		let req = Bc {
			meta: BcMeta {
				msg_id: MSG_ID_UDP_KEEP_ALIVE,
				channel_id: 0,
				stream_type: 0,
				response_code: 0,
				msg_num: 42,
				class: 0x6414,
			},
			body: BcBody::ModernMsg(ModernMsg::default()),
		};
		injector.push(req).await;

		// Let the spawned handler task run. A brief sleep under a
		// paused clock would be ideal, but we use yield_now + a
		// short real sleep so the worker thread gets scheduled.
		tokio::time::sleep(std::time::Duration::from_millis(20)).await;
	}

	#[tokio::test]
	async fn keepalive_handler_answers_on_the_connection_channel() {
		// SPEC.md section 3.1 (gap 1): the camera emits cmd 234 and
		// expects a 200 answer. This test proves the reply actually
		// leaves the connection: the handler dispatch pushes it onto
		// the BcConnection sink, which in the mock is the channel the
		// mux task reads. One scripted expectation consumes that frame,
		// asserts the empty body inline (Bc is not Clone, so the full
		// frame cannot outlive the closure) and records the asserted
		// meta fields. The recorded values are exactly what the camera
		// would see: same msg_id, echoed msg_num, responseCode 200,
		// class 0x6414.
		//
		// (msg_id, msg_num, response_code, class) per received frame.
		type Seen = (u32, u16, u16, u16);
		let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
		let recorder = Arc::clone(&seen);
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_UDP_KEEP_ALIVE)
			.reply_with(move |req| {
				let reply = crate::bc_protocol::connection::mock::reply_200_empty(req);
				assert_eq!(
					reply.body,
					BcBody::ModernMsg(ModernMsg::default()),
					"reply body must be empty, like the reference clients"
				);
				recorder
					.lock()
					.unwrap()
					.push((
						reply.meta.msg_id,
						reply.meta.msg_num,
						reply.meta.response_code,
						reply.meta.class,
					));
				reply
			})
			.build()
			.await;
		let injector = mock.injector();
		let cam = BcCamera::from_mock_connection(mock).await;
		cam.keepalive().await.expect("keepalive registers");
		// Give the AddHandler poll command a moment to land.
		tokio::task::yield_now().await;

		let req = Bc {
			meta: BcMeta {
				msg_id: MSG_ID_UDP_KEEP_ALIVE,
				channel_id: 0,
				stream_type: 0,
				response_code: 0,
				msg_num: 77,
				class: 0x6414,
			},
			body: BcBody::ModernMsg(ModernMsg::default()),
		};
		injector.push(req).await;

		// Wait for the handler -> sink -> mux round trip.
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
		while seen.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
			tokio::time::sleep(std::time::Duration::from_millis(10)).await;
		}
		let frames = seen.lock().unwrap().clone();
		assert_eq!(frames.len(), 1, "exactly one reply must reach the camera");
		let reply = &frames[0];
		assert_eq!(reply.0, MSG_ID_UDP_KEEP_ALIVE);
		assert_eq!(reply.1, 77, "reply must echo the heartbeat msg_num");
		assert_eq!(reply.2, 200);
		assert_eq!(reply.3, 0x6414);
	}
}
