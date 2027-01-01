// The server IPC: every wrapper of `ipc.ts` goes through the generated bindings, and
// `describeFeatureIpc` pins the route, every command, the camelCase argument names and the value
// each argument carries.
// @vitest-environment jsdom
import { describeFeatureIpc } from "@tests/helpers/feature-ipc";
import manifest from "../feature.json";
import * as ipc from "../web/ipc";

const patch = { name: "Renamed" };
const input = {
  name: "Studio",
  context: "desktop-linux",
  vaultPath: "/srv/vault",
  vaultVolume: null,
  dataVolume: "writer-data",
  port: 8443,
  bind: "127.0.0.1",
  address: null,
  image: "img:1",
};

const message = {
  chatId: "chat-1",
  messageId: "m1",
  text: "look",
  prompt: null,
  context: [],
  files: ["a.png"],
  again: false,
};
const gitSetup = { auth: "deploy-key" as const, hostKeys: ["SHA256:x"] };
const machine = { host: "homeserver", user: "me", port: 22, name: "homeserver" };

describeFeatureIpc({
  id: manifest.id,
  commands: manifest.rust.commands,
  calls: {
    server_hosts_list: { call: () => ipc.hostsList(), args: {} },
    server_setups: { call: () => ipc.setups(), args: {} },
    server_host_update: { call: () => ipc.hostUpdate("h1", patch), args: { id: "h1", patch } },
    server_host_remove: { call: () => ipc.hostRemove("h1"), args: { id: "h1" } },
    server_test_connection: { call: () => ipc.testConnection("h1"), args: { id: "h1" } },
    server_info: { call: () => ipc.hostInfo("h1"), args: { id: "h1" } },
    server_pair: {
      call: () => ipc.pair("Studio", "127.0.0.1:8443", "pin1", "host-1", "CODE"),
      args: {
        name: "Studio",
        address: "127.0.0.1:8443",
        pin: "pin1",
        hostId: "host-1",
        code: "CODE",
      },
    },
    server_logs_tail: {
      call: () => ipc.logsTail("h1", "serve", 10),
      args: { id: "h1", target: "serve", limit: 10 },
    },
    server_container_logs: {
      call: () => ipc.containerLogs("writer-server", "ctx", 20),
      args: { container: "writer-server", context: "ctx", lines: 20 },
    },
    server_devices_list: { call: () => ipc.devicesList("h1"), args: { id: "h1" } },
    server_devices_revoke: {
      call: () => ipc.devicesRevoke("h1", "dev-2"),
      args: { id: "h1", deviceId: "dev-2" },
    },
    server_agents_install: {
      call: () => ipc.agentsInstall("h1", "claude", true),
      args: { id: "h1", backend: "claude", update: true },
    },
    server_credentials_status: {
      call: () => ipc.credentialsStatus("h1", "opencode"),
      args: { id: "h1", backend: "opencode" },
    },
    server_credentials_delete: {
      call: () => ipc.credentialsDelete("h1", "claude"),
      args: { id: "h1", backend: "claude" },
    },
    server_chat_card_view: {
      call: () => ipc.chatCardView("h1", "chat-1", "card-1"),
      args: { hostId: "h1", chatId: "chat-1", cardId: "card-1" },
    },
    server_chat_card_answer: {
      call: () => ipc.chatCardAnswer("h1", "chat-1", "card-1", { chose: "yes" }),
      args: { hostId: "h1", chatId: "chat-1", cardId: "card-1", reply: { chose: "yes" } },
    },
    server_chat_send: {
      call: () => ipc.chatSend("h1", message),
      args: { hostId: "h1", message },
    },
    server_chat_send_cancel: {
      call: () => ipc.chatSendCancel("m1"),
      args: { messageId: "m1" },
    },
    server_chat_file_stamps: {
      call: () => ipc.chatFileStamps(["a.png"]),
      args: { paths: ["a.png"] },
    },
    server_chat_picture: {
      call: () => ipc.chatPicture("h1", "chat-1", "assets/a.png"),
      args: { hostId: "h1", chatId: "chat-1", path: "assets/a.png" },
    },
    server_secrets_list: { call: () => ipc.secretsList("h1"), args: { id: "h1" } },
    server_secret_enter: {
      call: () => ipc.secretEnter("h1", "JIRA_TOKEN"),
      args: { id: "h1", name: "JIRA_TOKEN" },
    },
    server_secrets_send_open: { call: () => ipc.secretsSendOpen("h1"), args: { id: "h1" } },
    server_secrets_import_open: { call: () => ipc.secretsImportOpen("h1"), args: { id: "h1" } },
    server_secrets_delete: {
      call: () => ipc.secretsDelete("h1", "JIRA_TOKEN"),
      args: { id: "h1", name: "JIRA_TOKEN" },
    },
    ...Object.fromEntries(
      (
        [
          ["server_mcp_read", ipc.mcpRead],
          ["server_mcp_view", ipc.mcpView],
          ["server_mcp_check", ipc.mcpCheck],
        ] as const
      ).map(([command, call]) => [
        command,
        { call: () => call("h1", "claude"), args: { id: "h1", backend: "claude" } },
      ]),
    ),
    server_mcp_enter: {
      call: () => ipc.mcpEnter("h1", "claude", "notes", "path"),
      args: { id: "h1", backend: "claude", server: "notes", name: "path" },
    },
    server_mcp_send: {
      call: () => ipc.mcpSend("h1", "claude", ["notes"]),
      args: { id: "h1", backend: "claude", servers: ["notes"] },
    },
    ...Object.fromEntries(
      (
        [
          ["server_mcp_sign_in", ipc.mcpSignIn],
          ["server_mcp_sign_in_cancel", ipc.mcpSignInCancel],
        ] as const
      ).map(([command, call]) => [
        command,
        {
          call: () => call("h1", "claude", "notes"),
          args: { id: "h1", backend: "claude", server: "notes" },
        },
      ]),
    ),
    server_mcp_sign_in_answer: {
      call: () => ipc.mcpSignInAnswer("h1", "claude", "notes", "http://localhost/?code=c"),
      args: {
        id: "h1",
        backend: "claude",
        server: "notes",
        address: "http://localhost/?code=c",
      },
    },
    server_mcp_close: { call: () => ipc.mcpClose("h1"), args: { id: "h1" } },
    server_credentials_put: {
      call: () => ipc.credentialsPut("h1", "claude", "oauth-token", "secret1"),
      args: { id: "h1", backend: "claude", kind: "oauth-token", value: "secret1" },
    },
    server_forward_login: {
      call: () => ipc.forwardLogin("h1", "opencode"),
      args: { id: "h1", backend: "opencode" },
    },
    server_login_start: {
      call: () => ipc.loginStart("h1", "claude"),
      args: { id: "h1", backend: "claude" },
    },
    server_login_input: {
      call: () => ipc.loginInput("login-1", "code-1234"),
      args: { loginId: "login-1", line: "code-1234" },
    },
    server_login_stop: {
      call: () => ipc.loginStop("login-1"),
      args: { loginId: "login-1" },
    },
    server_docker_info: { call: () => ipc.dockerInfo(), args: {} },
    server_start_and_pair: { call: () => ipc.startAndPair(input), args: { input } },
    server_remote_check: {
      call: () => ipc.remoteCheck("run-1", machine),
      args: { run: "run-1", input: machine },
    },
    server_remote_cancel: { call: () => ipc.remoteCancel("run-1"), args: { run: "run-1" } },
    server_update_info: { call: () => ipc.updateInfo("h1"), args: { id: "h1" } },
    server_update_host: { call: () => ipc.updateHost("h1"), args: { id: "h1" } },
    server_stop_setup: { call: () => ipc.stopSetup("ctx"), args: { context: "ctx" } },
    server_start_host: { call: () => ipc.startHost("h1"), args: { id: "h1" } },
    server_stop_host: { call: () => ipc.stopHost("h1"), args: { id: "h1" } },
    server_remove_host: {
      call: () => ipc.removeHost("h1", true),
      args: { id: "h1", deleteVolumes: true },
    },
    server_follow_subscribe: {
      call: () => ipc.followSubscribe("h1", "c1", 5, "s1"),
      args: { hostId: "h1", chatId: "c1", afterSeq: 5, stream: "s1" },
    },
    server_follow_unsubscribe: {
      call: () => ipc.followUnsubscribe("h1", 7),
      args: { hostId: "h1", subscriptionId: 7 },
    },
    server_chat_read: {
      call: () => ipc.chatRead("h1", "c1"),
      args: { hostId: "h1", chatId: "c1" },
    },
    server_chat_action: {
      call: () => ipc.chatAction("h1", "c1", "pin", "Title"),
      args: { hostId: "h1", chatId: "c1", action: "pin", title: "Title" },
    },
    server_ownership_take: {
      call: () => ipc.ownershipTake("h1", "c1", "req-1"),
      args: { hostId: "h1", chatId: "c1", requestId: "req-1" },
    },
    server_ownership_take_cancel: {
      call: () => ipc.ownershipTakeCancel("h1", "c1", "req-1"),
      args: { hostId: "h1", chatId: "c1", requestId: "req-1" },
    },
    server_move_chat_to_host: {
      call: () => ipc.moveChatToHost("h1", "c1"),
      args: { hostId: "h1", chatId: "c1" },
    },
    server_connection_status: {
      call: () => ipc.connectionStatus("h1"),
      args: { hostId: "h1" },
    },
    server_can_move_chat: {
      call: () => ipc.canMoveChat("host-device"),
      args: { owner: "host-device" },
    },
    server_gateway_config_get: {
      call: () => ipc.gatewayConfigGet("h1"),
      args: { hostId: "h1" },
    },
    server_gateway_config_set: {
      call: () => ipc.gatewayConfigSet("h1", { enabled: true, defaultAgent: "claude" }),
      args: { hostId: "h1", config: { enabled: true, defaultAgent: "claude" } },
    },
    server_gateway_login: {
      call: () => ipc.gatewayLogin("h1", "https://matrix.example", "@bot:example", "pw", "tok"),
      args: {
        hostId: "h1",
        homeserver: "https://matrix.example",
        user: "@bot:example",
        password: "pw",
        accessToken: "tok",
      },
    },
    server_gateway_pairing_code: {
      call: () => ipc.gatewayPairingCode("h1"),
      args: { hostId: "h1" },
    },
    server_gateway_status: {
      call: () => ipc.gatewayStatus("h1"),
      args: { hostId: "h1" },
    },
    server_git_defaults: {
      call: () => ipc.gitDefaults("git@github.com:ada/notes.git"),
      args: { url: "git@github.com:ada/notes.git" },
    },
    server_git_view: { call: () => ipc.gitView("h1"), args: { id: "h1" } },
    server_git_prepare: {
      call: () => ipc.gitPrepare("h1", "git@github.com:ada/notes.git", "made", true, false),
      args: {
        id: "h1",
        url: "git@github.com:ada/notes.git",
        key: "made",
        newKey: true,
        chosen: false,
      },
    },
    server_git_setup: {
      call: () => ipc.gitSetup("h1", gitSetup),
      args: { id: "h1", setup: gitSetup },
    },
    server_git_sync: { call: () => ipc.gitSync("h1"), args: { id: "h1" } },
    server_git_can_add: { call: () => ipc.gitCanAdd("h1"), args: { id: "h1" } },
    server_git_key_add: {
      call: () => ipc.gitKeyAdd("h1", "git@github.com:ada/notes.git", "ssh-ed25519 AAAA"),
      args: { id: "h1", url: "git@github.com:ada/notes.git", publicKey: "ssh-ed25519 AAAA" },
    },
    server_git_tidy: {
      call: () => ipc.gitTidy("h1", ["ssh-ed25519 AAAA"]),
      args: { id: "h1", dismissed: ["ssh-ed25519 AAAA"] },
    },
    server_git_keys_left: {
      call: () => ipc.gitKeysLeft(["ssh-ed25519 AAAA"]),
      args: { dismissed: ["ssh-ed25519 AAAA"] },
    },
    server_git_remove: { call: () => ipc.gitRemove("h1"), args: { id: "h1" } },
    server_gateway_verification_accept: {
      call: () => ipc.gatewayVerificationAccept("h1", "flow-1"),
      args: { hostId: "h1", flowId: "flow-1" },
    },
    server_gateway_verification_reject: {
      call: () => ipc.gatewayVerificationReject("h1", "flow-1"),
      args: { hostId: "h1", flowId: "flow-1" },
    },
  },
});
