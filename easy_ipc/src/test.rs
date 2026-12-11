use std::thread::{sleep, spawn};
use std::time::Duration;

use interprocess::local_socket::{GenericNamespaced, NameType};
use serde::{Deserialize, Serialize};

use crate::error::{ConnectionError, InitError};
use crate::handlers::clean;
use crate::prelude::*;

macro_rules! define_model {
    (
    $model_name:ident : $socket_name:literal,
    $server_enum:ident {$($s_msg:ident),* $(,)+},
    $client_enum:ident {$($c_msg:ident),* $(,)+},
) => {
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    enum $server_enum {
        $($s_msg),*
    }
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    enum $client_enum {
        $($c_msg),*
    }
    struct $model_name;
    impl IpcModel for $model_name {
        type ServerMsg = $server_enum;
        type ClientMsg = $client_enum;

        fn model() -> Result<ClientServerModel<Self::ClientMsg, Self::ServerMsg>, InitError> {
            let socket_name = $socket_name;
            Ok(ClientServerOptions::new($crate::namespace::namespace(socket_name)?)
                .disable_single_server_check()
                .handlers(|_model| {})
                .create())
        }
    }
    };
}

#[test]
fn basic_multi_client() {
    define_model!(
        BasicModel: "basic_multi_client.socket",
        ServerMessage {
            Pong,
        },
        ClientMessage {
            Ping,
        },
    );

    let model = BasicModel::model().unwrap();
    clean(&model.options().socket_name);
    let server = BasicModel::server().unwrap();

    let mut handles = Vec::new();
    let num_conn = 10;

    let handle = spawn(move || {
        let mut count = 0;
        for mut conn in server.connections().map(|c| c.unwrap()) {
            count += 1;
            assert_eq!(conn.receive().unwrap(), ClientMessage::Ping);
            conn.send(ServerMessage::Pong).unwrap();
            // Break after reaching the correct number of connections
            if count >= num_conn {
                break;
            }
        }
    });
    handles.push(handle);

    for _ii in 0..num_conn {
        let mut client = BasicModel::client().unwrap();
        let handle = spawn(move || {
            client.send(ClientMessage::Ping).unwrap();
            assert_eq!(client.receive().unwrap(), ServerMessage::Pong);
            sleep(Duration::from_millis(50));
        });

        handles.push(handle);
    }

    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn basic_multi_server() {
    define_model!(
        BasicModel: "basic_multi_server.socket",
        ServerMessage {
            Pong,
        },
        ClientMessage {
            Ping,
        },
    );

    let model = BasicModel::model().unwrap();
    clean(&model.options().socket_name);
    let _server = BasicModel::server().unwrap();
    // A second server on an already-bound socket fails. The `replace_existing_socket` feature
    // only affects filesystem-path sockets; namespaced sockets (used here on Linux) have no file
    // to delete, so AddrInUse always indicates a live server.
    assert!(matches!(
        BasicModel::server().unwrap_err(),
        InitError::SocketAlreadyExists,
    ));
}

/// Verifies that, with the `replace_existing_socket` feature enabled, a new server deletes a
/// stale filesystem socket file left behind by a crashed process and successfully binds.
#[cfg(feature = "replace_existing_socket")]
#[test]
fn replace_stale_filesystem_socket() {
    use std::path::PathBuf;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    enum ServerMessage {
        Pong,
    }
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    enum ClientMessage {
        Ping,
    }
    struct StaleModel;
    impl IpcModel for StaleModel {
        type ServerMsg = ServerMessage;
        type ClientMsg = ClientMessage;
        fn model() -> Result<ClientServerModel<Self::ClientMsg, Self::ServerMsg>, InitError> {
            // Use a multi-component path to force a filesystem socket (bypassing namespaced
            // sockets) so we can simulate a stale socket file.
            let dir = std::env::temp_dir();
            let path: PathBuf = dir.join("easy_ipc_replace_stale_test.sock");
            // Ensure a clean slate.
            let _ = std::fs::remove_file(&path);
            Ok(ClientServerOptions::new(path)
                .disable_single_server_check()
                .handlers(|_model| {})
                .create())
        }
    }

    let model = StaleModel::model().unwrap();
    let socket_path = model.options().socket_name.clone();
    // Simulate a stale socket file left behind by a crashed process.
    std::fs::write(&socket_path, b"stale").unwrap();
    assert!(socket_path.try_exists().unwrap());

    // With the feature enabled, the server should delete the stale file and bind successfully.
    let _server = StaleModel::server().unwrap();

    // Clean up after the test.
    drop(_server);
    let _ = std::fs::remove_file(&socket_path);
}

#[test]
fn basic_send_receive() {
    define_model!(
        BasicModel: "basic_send_receive.socket",
        ServerMessage {
            Pong,
        },
        ClientMessage {
            Ping,
        },
    );

    let model = BasicModel::model().unwrap();
    clean(&model.options().socket_name);

    let server = BasicModel::server().unwrap();
    if !GenericNamespaced::is_supported() {
        assert!(matches!(model.options().socket_name.try_exists(), Ok(true)));
    }

    let handle = spawn(move || {
        for conn in server.connections() {
            let mut conn = conn.unwrap();
            assert_eq!(ClientMessage::Ping, conn.receive().unwrap());
            conn.send(ServerMessage::Pong).unwrap();
            break;
        }
    });

    let mut client = BasicModel::client().unwrap();
    client.send(ClientMessage::Ping).unwrap();
    assert_eq!(ServerMessage::Pong, client.receive().unwrap());

    // This makes sure the server is dropped
    handle.join().unwrap();

    // Now the socket shouldn't exist anymore
    assert!(matches!(
        model.options().socket_name.try_exists(),
        Ok(false)
    ));

    // Server is closed, should get errors when sending and receiving
    assert!(matches!(
        client.send(ClientMessage::Ping).unwrap_err(),
        ConnectionError::WriteFailed(_)
    ));
    assert!(matches!(
        client.receive().unwrap_err(),
        ConnectionError::UnexepctedEof
    ));
}

#[test]
fn receives_payload_larger_than_the_buffer() {
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    enum ServerMessage {
        Received,
    }
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    enum ClientMessage {
        Data(String),
    }
    struct LargePayloadModel;
    impl IpcModel for LargePayloadModel {
        type ServerMsg = ServerMessage;
        type ClientMsg = ClientMessage;

        fn model() -> Result<ClientServerModel<Self::ClientMsg, Self::ServerMsg>, InitError> {
            Ok(
                ClientServerOptions::new(crate::namespace::namespace("large_payload.socket")?)
                    .disable_single_server_check()
                    .handlers(|_model| {})
                    .create(),
            )
        }
    }

    let model = LargePayloadModel::model().unwrap();
    clean(&model.options().socket_name);
    let server = LargePayloadModel::server().unwrap();
    let payload = "x".repeat(64 * 1024);

    let handle = spawn(move || {
        let mut connection = server.connections().next().unwrap().unwrap();
        assert_eq!(connection.receive().unwrap(), ClientMessage::Data(payload));
        connection.send(ServerMessage::Received).unwrap();
    });

    let mut client = LargePayloadModel::client().unwrap();
    client
        .send(ClientMessage::Data("x".repeat(64 * 1024)))
        .unwrap();
    assert_eq!(client.receive().unwrap(), ServerMessage::Received);
    handle.join().unwrap();
}

#[test]
fn connection_errors_are_displayable() {
    let errors = [
        ConnectionError::HeaderMismatch,
        ConnectionError::PacketTooLarge,
        ConnectionError::UnexepctedEof,
        ConnectionError::WriteFailed(std::io::Error::other("write")),
        ConnectionError::ReadFailed(std::io::Error::other("read")),
        ConnectionError::InitError(std::io::Error::other("init")),
    ];

    for error in errors {
        assert!(!error.to_string().is_empty());
    }
}
