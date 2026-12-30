use super::{Client, ClientError, ClientIdentity, read_frame_async};
use cob_server_protocol::{
    ClientMessage, ErrorCode, PROTOCOL_VERSION, ProtocolError, ServerMessage, decode, echo_payload,
    encode,
};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader, duplex};

#[tokio::test]
async fn handshake_against_scripted_stream() {
    // Server side: read hello, answer welcome, answer one request, close.
    let (client_side, server_side) = duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read_half, mut write_half) = tokio::io::split(server_side);
        let mut reader = BufReader::new(read_half);
        let frame = read_frame_async(&mut reader).await.unwrap().unwrap();
        let hello: ClientMessage = decode(&frame).unwrap();
        assert!(matches!(hello, ClientMessage::Hello { .. }));
        let welcome = ServerMessage::Welcome {
            protocol_version: PROTOCOL_VERSION,
            server_version: "0.2.4".into(),
            platform: cob_server_protocol::PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            capabilities: vec!["health".into(), "echo".into()],
            heartbeat_interval_ms: 50,
        };
        let mut bytes = encode(&welcome).unwrap();
        bytes.push(b'\n');
        write_half.write_all(&bytes).await.unwrap();
        write_half.flush().await.unwrap();

        loop {
            let frame = match read_frame_async(&mut reader).await {
                Ok(Some(frame)) => frame,
                _ => break,
            };
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    let result = match method.as_str() {
                        "echo" => echo_payload(&params)
                            .map(|payload| serde_json::json!({"payload": payload})),
                        "health" => Ok(serde_json::json!({
                            "status":"ok",
                            "server_version":"0.2.4",
                            "protocol_version":PROTOCOL_VERSION,
                            "platform":{"os":"linux","arch":"x86_64"},
                            "uptime_ms":1
                        })),
                        _ => Err(ProtocolError::new(
                            ErrorCode::UnknownMethod,
                            "unknown method",
                        )),
                    };
                    let reply = match result {
                        Ok(value) => ServerMessage::response_ok(id, value),
                        Err(error) => ServerMessage::response_err(id, error),
                    };
                    let mut bytes = encode(&reply).unwrap();
                    bytes.push(b'\n');
                    write_half.write_all(&bytes).await.unwrap();
                    write_half.flush().await.unwrap();
                }
                ClientMessage::Ping { id } => {
                    let mut bytes = encode(&ServerMessage::Pong { id }).unwrap();
                    bytes.push(b'\n');
                    write_half.write_all(&bytes).await.unwrap();
                    write_half.flush().await.unwrap();
                }
                ClientMessage::Goodbye => break,
                _ => {}
            }
        }
    });

    let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
        .await
        .unwrap();
    assert_eq!(welcome.server_version, "0.2.4");
    assert_eq!(welcome.capabilities, vec!["health", "echo"]);
    let health = client.health().await.unwrap();
    assert_eq!(health.status, "ok");
    let echoed = client.echo(serde_json::json!({"k": [1, 2]})).await.unwrap();
    assert_eq!(echoed, serde_json::json!({"k": [1, 2]}));
    client.ping(Duration::from_secs(1)).await.unwrap();
    let unknown = client.request("nope", serde_json::json!({})).await;
    match unknown {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::UnknownMethod),
        other => panic!("expected unknown_method, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}
