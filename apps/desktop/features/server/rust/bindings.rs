//! The server feature's typed IPC surface: its one command list and the TypeScript exporter.
use super::{
    commands, connections, followed_cards, followed_send, git_setup, login, mcp_setup, mcp_signin,
    remote_setup, secret_send, update,
};
use tauri::{Runtime, Wry};
use tauri_specta::{collect_commands, Builder};

pub fn builder<R: Runtime>() -> Builder<R> {
    Builder::<R>::new()
        .plugin_name("server")
        .dangerously_cast_bigints_to_number()
        .disable_serde_phases()
        .constant("dataVolume", commands::DATA_VOLUME)
        .constant("vaultVolume", commands::VAULT_VOLUME)
        // the payloads of the feature's events
        .typ::<commands::StartProgress>()
        .typ::<remote_setup::RemoteProgress>()
        .typ::<login::LoginOutput>()
        .typ::<login::LoginFinished>()
        .typ::<mcp_signin::McpSignInChanged>()
        .typ::<connections::FollowEventPayload>()
        .typ::<connections::FollowResyncPayload>()
        .typ::<connections::ConnectionStatusPayload>()
        .typ::<followed_send::ChatSendProgress>()
        .commands(collect_commands![
            commands::server_hosts_list::<Wry>,
            commands::server_setups::<Wry>,
            commands::server_host_update::<Wry>,
            commands::server_host_remove::<Wry>,
            commands::server_test_connection::<Wry>,
            commands::server_info::<Wry>,
            commands::server_pair::<Wry>,
            commands::server_logs_tail::<Wry>,
            commands::server_container_logs::<Wry>,
            commands::server_devices_list::<Wry>,
            commands::server_devices_revoke::<Wry>,
            commands::server_agents_install::<Wry>,
            commands::server_credentials_status::<Wry>,
            commands::server_credentials_put::<Wry>,
            commands::server_credentials_delete::<Wry>,
            commands::server_secrets_list::<Wry>,
            commands::server_secret_enter::<Wry>,
            commands::server_secrets_delete::<Wry>,
            secret_send::server_secrets_send_open::<Wry>,
            secret_send::server_secrets_import_open::<Wry>,
            mcp_setup::server_mcp_read::<Wry>,
            mcp_setup::server_mcp_view::<Wry>,
            mcp_setup::server_mcp_check::<Wry>,
            mcp_setup::server_mcp_enter::<Wry>,
            mcp_setup::server_mcp_send::<Wry>,
            mcp_setup::server_mcp_close::<Wry>,
            mcp_signin::server_mcp_sign_in::<Wry>,
            mcp_signin::server_mcp_sign_in_answer::<Wry>,
            mcp_signin::server_mcp_sign_in_cancel::<Wry>,
            commands::server_forward_login::<Wry>,
            commands::server_login_start::<Wry>,
            commands::server_login_input::<Wry>,
            commands::server_login_stop::<Wry>,
            commands::server_docker_info,
            remote_setup::server_remote_check::<Wry>,
            remote_setup::server_remote_cancel::<Wry>,
            commands::server_start_and_pair::<Wry>,
            commands::server_stop_setup::<Wry>,
            update::server_start_host::<Wry>,
            commands::server_stop_host::<Wry>,
            commands::server_remove_host::<Wry>,
            update::server_update_info::<Wry>,
            update::server_update_host::<Wry>,
            commands::server_follow_subscribe::<Wry>,
            commands::server_follow_unsubscribe::<Wry>,
            commands::server_chat_read::<Wry>,
            commands::server_chat_action::<Wry>,
            followed_cards::server_chat_card_view::<Wry>,
            followed_cards::server_chat_card_answer::<Wry>,
            followed_send::server_chat_send::<Wry>,
            followed_send::server_chat_send_cancel::<Wry>,
            followed_send::server_chat_picture::<Wry>,
            followed_send::server_chat_file_stamps::<Wry>,
            commands::server_ownership_take::<Wry>,
            commands::server_ownership_take_cancel::<Wry>,
            commands::server_move_chat_to_host::<Wry>,
            commands::server_connection_status::<Wry>,
            commands::server_can_move_chat::<Wry>,
            commands::server_gateway_config_get::<Wry>,
            commands::server_gateway_config_set::<Wry>,
            commands::server_gateway_login::<Wry>,
            commands::server_gateway_pairing_code::<Wry>,
            commands::server_gateway_status::<Wry>,
            commands::server_gateway_verification_accept::<Wry>,
            commands::server_gateway_verification_reject::<Wry>,
            git_setup::server_git_defaults::<Wry>,
            git_setup::server_git_view::<Wry>,
            git_setup::server_git_prepare::<Wry>,
            git_setup::server_git_setup::<Wry>,
            git_setup::server_git_sync::<Wry>,
            git_setup::server_git_can_add::<Wry>,
            git_setup::server_git_key_add::<Wry>,
            git_setup::server_git_tidy::<Wry>,
            git_setup::server_git_keys_left::<Wry>,
            git_setup::server_git_remove::<Wry>,
        ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use specta_typescript::Typescript;
    use std::path::PathBuf;

    const HEADER: &str = "// GENERATED by `WRITER_UPDATE_BINDINGS=1 cargo test bindings` from features/server/rust. Do not edit.\n// Only `ipc.ts` imports this file (and the tests that read it).\n/* eslint-disable */\n";

    fn bindings_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../features/server/web/bindings.ts")
    }

    fn render() -> String {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("bindings.ts");
        builder::<Wry>()
            .export(Typescript::default().header(HEADER), &out)
            .expect("bindings export");
        std::fs::read_to_string(out).unwrap()
    }

    #[test]
    fn the_checked_in_bindings_match_the_commands() {
        let fresh = render();
        let path = bindings_path();
        if std::env::var_os("WRITER_UPDATE_BINDINGS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &fresh).unwrap();
            return;
        }
        let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            checked_in == fresh,
            "features/server/web/bindings.ts is stale: run `WRITER_UPDATE_BINDINGS=1 cargo test bindings` and commit it"
        );
    }
}
