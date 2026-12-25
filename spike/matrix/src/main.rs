//! Phase-0 `matrix-sdk` spike for Writer server mode (SPECs/server-mode-spec.md §9.1).
//!
//! Runs the six proofs against a Matrix homeserver with two bot accounts:
//!   1. password login, session persisted (sqlite store + saved session)
//!   2. create a Megolm-encrypted room before invite, invite + join
//!   3. send/receive in the encrypted room
//!   4. read sender user id + sender device id + device verification state
//!   5. refuse an unencrypted room (join/read/send)
//!   6. SAS verification end to end with emojis surfaced to the caller

mod emoji;
mod gate;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use matrix_sdk::{
    authentication::matrix::MatrixSession,
    config::{SyncSettings, SyncToken},
    deserialized_responses::EncryptionInfo,
    encryption::identities::Device,
    encryption::verification::{
        Emoji, SasState, SasVerification, VerificationRequest, VerificationRequestState,
    },
    room::Room,
    ruma::{
        api::client::room::create_room::v3::{Request as CreateRoomRequest, RoomPreset},
        events::{
            key::verification::VerificationMethod,
            room::{
                encryption::RoomEncryptionEventContent,
                message::{MessageType, RoomMessageEventContent, SyncRoomMessageEvent},
            },
            AnyStrippedStateEvent, AnyToDeviceEvent, InitialStateEvent,
        },
        serde::Raw,
        DeviceId, EventId, OwnedEventId, OwnedRoomId, RoomId, UserId,
    },
    Client, EncryptionState, RoomState,
};
use tokio::{sync::Mutex, task::JoinHandle};

use crate::emoji::sas_emoji_status;
use crate::gate::{require_encrypted, require_encrypted_invite, Refusal};

fn required_env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("missing environment variable {name}"))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

async fn open_client(homeserver: &str, store_dir: &Path) -> Result<Client> {
    fs::create_dir_all(store_dir)?;
    let client = Client::builder()
        .homeserver_url(homeserver)
        .sqlite_store(store_dir.join("store"), Some("spike-store-passphrase"))
        .build()
        .await
        .with_context(|| format!("build client at {}", store_dir.display()))?;
    Ok(client)
}

async fn restore_from_file(client: &Client, session_file: &Path) -> Result<()> {
    let bytes = fs::read(session_file).context("read session file")?;
    let session: MatrixSession = serde_json::from_slice(&bytes).context("parse session file")?;
    client
        .restore_session(session)
        .await
        .context("restore session")?;
    Ok(())
}

async fn login_or_restore(
    client: &Client,
    user: &str,
    password: &str,
    session_file: &Path,
    display_name: &str,
) -> Result<(
    bool,
    matrix_sdk::ruma::OwnedUserId,
    matrix_sdk::ruma::OwnedDeviceId,
)> {
    let restored = session_file.exists();
    if restored {
        restore_from_file(client, session_file).await?;
    } else {
        let response = client
            .matrix_auth()
            .login_username(user, password)
            .initial_device_display_name(display_name)
            .send()
            .await
            .context("password login")?;
        let session = client
            .matrix_auth()
            .session()
            .ok_or_else(|| anyhow!("no session after login"))?;
        write_private(session_file, &serde_json::to_vec(&session)?)?;
        drop(response);
    }
    let user_id = client
        .user_id()
        .ok_or_else(|| anyhow!("no user id"))?
        .to_owned();
    let device_id = client
        .device_id()
        .ok_or_else(|| anyhow!("no device id"))?
        .to_owned();
    Ok((restored, user_id, device_id))
}

async fn wait_e2ee_ready(client: &Client, label: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if client.encryption().get_own_device().await?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("{label}: own device keys not uploaded in time");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn sync_settings() -> SyncSettings {
    SyncSettings::new()
        .timeout(Duration::from_secs(1))
        .token(SyncToken::ReusePrevious)
}

async fn sync_once(client: &Client) -> Result<()> {
    client
        .sync_once(sync_settings())
        .await
        .map(|_| ())
        .context("sync_once")
}

async fn wait_for_invite(
    client: &Client,
    room_id: &RoomId,
    timeout: Duration,
) -> Result<Vec<Raw<AnyStrippedStateEvent>>> {
    let deadline = Instant::now() + timeout;
    loop {
        let response = client
            .sync_once(sync_settings())
            .await
            .context("sync waiting invite")?;
        if let Some(invited) = response.rooms.invited.get(room_id) {
            return Ok(invited.invite_state.events.clone());
        }
        if Instant::now() >= deadline {
            bail!("invite for {room_id} did not arrive in time");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_joined(client: &Client, room_id: &RoomId, timeout: Duration) -> Result<Room> {
    let deadline = Instant::now() + timeout;
    loop {
        let _ = client.sync_once(sync_settings()).await;
        if let Some(room) = client.get_room(room_id) {
            if room.state() == RoomState::Joined {
                return Ok(room);
            }
        }
        if Instant::now() >= deadline {
            bail!("room {room_id} not joined in time");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_encrypted(room: &Room, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let state = room
            .latest_encryption_state()
            .await
            .unwrap_or(EncryptionState::Unknown);
        if let Err(refusal) = require_encrypted(state) {
            if Instant::now() >= deadline {
                bail!("room {} not encrypted: {refusal}", room.room_id());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        return Ok(());
    }
}

async fn send_gated(room: &Room, body: &str) -> Result<OwnedEventId> {
    let state = room.encryption_state();
    require_encrypted(state).map_err(|refusal| anyhow!("send refused: {refusal}"))?;
    let result = room
        .send(RoomMessageEventContent::text_plain(body))
        .await
        .context("send encrypted message")?;
    Ok(result.response.event_id)
}

async fn read_gated(room: &Room, event_id: &EventId) -> Result<()> {
    let state = room.encryption_state();
    require_encrypted(state).map_err(|refusal| anyhow!("read refused: {refusal}"))?;
    room.event(event_id, None)
        .await
        .context("read room event")?;
    Ok(())
}

#[derive(Debug, Clone)]
struct ObservedMessage {
    room_id: OwnedRoomId,
    sender: String,
    sender_device: Option<String>,
    verification_state: String,
    body: Option<String>,
}

fn spawn_message_observer(
    client: &Client,
    captured: Arc<Mutex<Vec<ObservedMessage>>>,
) -> matrix_sdk::event_handler::EventHandlerHandle {
    client.add_event_handler(
        move |ev: SyncRoomMessageEvent, info: Option<EncryptionInfo>, room: Room| {
            let captured = captured.clone();
            async move {
                let matrix_sdk::ruma::events::SyncMessageLikeEvent::Original(original) = ev else {
                    return;
                };
                let body = match &original.content.msgtype {
                    MessageType::Text(text) => Some(text.body.clone()),
                    _ => None,
                };
                let (sender, sender_device, verification_state) = match info {
                    Some(info) => (
                        info.sender.to_string(),
                        info.sender_device.map(|d| d.to_string()),
                        format!("{:?}", info.verification_state),
                    ),
                    None => (original.sender.to_string(), None, "PlainText".to_owned()),
                };
                captured.lock().await.push(ObservedMessage {
                    room_id: room.room_id().to_owned(),
                    sender,
                    sender_device,
                    verification_state,
                    body,
                });
            }
        },
    )
}

async fn wait_for_message(
    client: &Client,
    captured: &Arc<Mutex<Vec<ObservedMessage>>>,
    room_id: &RoomId,
    body_contains: &str,
    timeout: Duration,
    background_syncing: bool,
) -> Result<ObservedMessage> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = captured
            .lock()
            .await
            .iter()
            .find(|m| {
                &m.room_id == room_id
                    && m.body
                        .as_deref()
                        .is_some_and(|body| body.contains(body_contains))
            })
            .cloned()
        {
            return Ok(found);
        }
        if !background_syncing {
            client
                .sync_once(sync_settings())
                .await
                .context("sync waiting message")?;
        }
        if Instant::now() >= deadline {
            bail!("message containing {body_contains:?} did not arrive in time");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn spawn_sync_loop(client: Client, label: &'static str) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Err(error) = client.sync_once(sync_settings()).await {
                println!("SYNC_LOOP_ERROR label={label} error={error}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
}

async fn wait_for_device(
    client: &Client,
    user: &UserId,
    device_id: &DeviceId,
    timeout: Duration,
) -> Result<Device> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(device) = client.encryption().get_device(user, device_id).await? {
            return Ok(device);
        }
        // Nudge a /keys/query for the user; returns None when no cross-signing.
        let _ = client.encryption().request_user_identity(user).await;
        if let Some(device) = client.encryption().get_device(user, device_id).await? {
            return Ok(device);
        }
        if Instant::now() >= deadline {
            bail!("device {user}/{device_id} keys did not arrive in time");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn wait_for_request(
    client: &Client,
    user: &UserId,
    flow_id: &str,
    timeout: Duration,
) -> Result<VerificationRequest> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(request) = client
            .encryption()
            .get_verification_request(user, flow_id)
            .await
        {
            return Ok(request);
        }
        if Instant::now() >= deadline {
            bail!("verification request {flow_id} not found in time");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_request_ready(request: &VerificationRequest, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match request.state() {
            VerificationRequestState::Ready { .. } => return Ok(()),
            VerificationRequestState::Cancelled(info) => {
                bail!("verification request cancelled: {info:?}")
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            bail!(
                "verification request not ready in time: {:?}",
                request.state()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_sas_emojis(
    sas: &SasVerification,
    label: &str,
    timeout: Duration,
) -> Result<([Emoji; 7], (u16, u16, u16))> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(emojis) = sas.emoji() {
            if let Some(decimals) = sas.decimals() {
                return Ok((emojis, decimals));
            }
        }
        if sas.is_cancelled() {
            bail!("SAS {label} cancelled: {:?}", sas.cancel_info());
        }
        if Instant::now() >= deadline {
            bail!(
                "SAS {label} emojis not ready in time: state={:?}",
                sas.state()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_sas_done(sas: &SasVerification, label: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if sas.is_done() {
            return Ok(());
        }
        if sas.is_cancelled() {
            bail!("SAS {label} cancelled: {:?}", sas.cancel_info());
        }
        if Instant::now() >= deadline {
            bail!("SAS {label} not done in time: state={:?}", sas.state());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn run() -> Result<()> {
    let homeserver = required_env("MATRIX_HOMESERVER")?;
    let bot_user = required_env("SPIKE_BOT_USER")?;
    let bot_password = required_env("SPIKE_BOT_PASSWORD")?;
    let verifier_user = required_env("SPIKE_VERIFIER_USER")?;
    let verifier_password = required_env("SPIKE_VERIFIER_PASSWORD")?;
    let store_root = std::env::var("SPIKE_STORE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/wc-p6-matrix-store"));
    let bot_dir = store_root.join("bot");
    let verifier_dir = store_root.join("verifier");
    let bot_session_file = bot_dir.join("session.json");
    let verifier_session_file = verifier_dir.join("session.json");

    // ---- Proof 1: login, session persisted ---------------------------------
    let bot = open_client(&homeserver, &bot_dir).await?;
    let (bot_restored, bot_id, bot_device) = login_or_restore(
        &bot,
        &bot_user,
        &bot_password,
        &bot_session_file,
        "writer-spike-bot",
    )
    .await?;
    println!(
        "PROOF1_LOGIN user={} device={} mode={}",
        bot_id,
        bot_device,
        if bot_restored {
            "restored-session"
        } else {
            "password-login"
        }
    );
    drop(bot);
    // Prove the session + sqlite store survive a client restart: no password
    // is used after this point for the bot.
    let bot = open_client(&homeserver, &bot_dir).await?;
    restore_from_file(&bot, &bot_session_file).await?;
    println!(
        "PROOF1_SESSION_PERSISTED user={} device={} restored_from_sqlite_store=true",
        bot.user_id().map(|u| u.to_string()).unwrap_or_default(),
        bot.device_id().map(|d| d.to_string()).unwrap_or_default()
    );

    let verifier = open_client(&homeserver, &verifier_dir).await?;
    let (verifier_restored, verifier_id, verifier_device) = login_or_restore(
        &verifier,
        &verifier_user,
        &verifier_password,
        &verifier_session_file,
        "writer-spike-verifier",
    )
    .await?;
    println!(
        "PROOF1_VERIFIER_LOGIN user={} device={} mode={}",
        verifier_id,
        verifier_device,
        if verifier_restored {
            "restored-session"
        } else {
            "password-login"
        }
    );
    wait_e2ee_ready(&bot, "bot", Duration::from_secs(30)).await?;
    wait_e2ee_ready(&verifier, "verifier", Duration::from_secs(30)).await?;

    // ---- Proof 2: encrypted room (Megolm before invite) + invite/join -------
    let mut create = CreateRoomRequest::new();
    create.initial_state = vec![InitialStateEvent::with_empty_state_key(
        RoomEncryptionEventContent::with_recommended_defaults(),
    )
    .to_raw_any()];
    create.invite = vec![verifier_id.clone()];
    create.preset = Some(RoomPreset::PrivateChat);
    let encrypted_room = bot
        .create_room(create)
        .await
        .context("create encrypted room")?;
    let room_id = encrypted_room.room_id().to_owned();
    println!(
        "PROOF2_ROOM_CREATED room={} invited={} initial_state=m.room.encryption",
        room_id, verifier_id
    );

    let invite_state = wait_for_invite(&verifier, &room_id, Duration::from_secs(30)).await?;
    let algorithm = match require_encrypted_invite(&invite_state) {
        Ok(algorithm) => algorithm,
        Err(refusal) => bail!("encrypted room invite refused by gate: {refusal}"),
    };
    println!(
        "PROOF2_INVITE_GATE room={} algorithm={} admitted=true",
        room_id, algorithm
    );

    let invited_room = verifier
        .get_room(&room_id)
        .ok_or_else(|| anyhow!("verifier has no invited room {room_id}"))?;
    invited_room.join().await.context("verifier join")?;
    let bot_room = wait_joined(&bot, &room_id, Duration::from_secs(30)).await?;
    let verifier_room = wait_joined(&verifier, &room_id, Duration::from_secs(30)).await?;
    wait_encrypted(&bot_room, Duration::from_secs(30)).await?;
    wait_encrypted(&verifier_room, Duration::from_secs(30)).await?;
    println!(
        "PROOF2_JOINED room={} members_bot_room=Encrypted members_verifier_room=Encrypted",
        room_id
    );

    // Give both clients a few syncs to learn room membership and device keys.
    for _ in 0..3 {
        sync_once(&bot).await?;
        sync_once(&verifier).await?;
    }

    // ---- Proof 3 + 4 (before SAS): send/receive, sender device + state ------
    let captured: Arc<Mutex<Vec<ObservedMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let _observer = spawn_message_observer(&verifier, captured.clone());

    let first_event = send_gated(&bot_room, "hello encrypted spike #1").await?;
    println!("PROOF3_SENT room={} event={}", room_id, first_event);
    // Flush bot's outgoing room-key requests, then let verifier sync it.
    sync_once(&bot).await?;
    let first = wait_for_message(
        &verifier,
        &captured,
        &room_id,
        "hello encrypted spike #1",
        Duration::from_secs(30),
        false,
    )
    .await?;
    read_gated(&verifier_room, &first_event).await?;
    println!(
        "PROOF3_RECEIVED room={} body={:?} sender={} sender_device={} verification_state={}",
        room_id,
        first.body,
        first.sender,
        first.sender_device.as_deref().unwrap_or("<none>"),
        first.verification_state
    );
    if first.sender != bot_id.as_str() {
        bail!("sender mismatch: {} != {bot_id}", first.sender);
    }
    if first.sender_device.as_deref() != Some(bot_device.as_str()) {
        bail!(
            "sender device mismatch: {:?} != {bot_device}",
            first.sender_device
        );
    }
    if first.verification_state != "Unverified(UnknownDevice)"
        && !first.verification_state.starts_with("Unverified")
    {
        bail!(
            "expected unverified before SAS, got {}",
            first.verification_state
        );
    }
    let bot_device_before = wait_for_device(
        &bot,
        &verifier_id,
        &verifier_device,
        Duration::from_secs(15),
    )
    .await?;
    let verifier_device_before =
        wait_for_device(&verifier, &bot_id, &bot_device, Duration::from_secs(15)).await?;
    println!(
        "PROOF4_ATTRIBUTION sender={} sender_device={} encryption_info_verification_state={} device_is_verified={}",
        first.sender,
        first.sender_device.as_deref().unwrap_or("<none>"),
        first.verification_state,
        verifier_device_before.is_verified()
    );
    if verifier_device_before.is_verified() {
        bail!("bot device unexpectedly verified before SAS");
    }
    let _ = bot_device_before;

    // ---- Proof 5: refuse an unencrypted room --------------------------------
    let mut plain_create = CreateRoomRequest::new();
    plain_create.invite = vec![verifier_id.clone()];
    plain_create.preset = Some(RoomPreset::PrivateChat);
    let plain_room = bot
        .create_room(plain_create)
        .await
        .context("create unencrypted room")?;
    let plain_room_id = plain_room.room_id().to_owned();
    println!("PROOF5_PLAIN_ROOM_CREATED room={}", plain_room_id);

    // An attacker/other client posts plaintext: the read path must refuse it.
    let plain_event = plain_room
        .send(RoomMessageEventContent::text_plain(
            "plaintext should never be read by the gateway",
        ))
        .await
        .context("seed plaintext event")?
        .response
        .event_id;
    let plain_state = plain_room
        .latest_encryption_state()
        .await
        .context("read plain room encryption state")?;
    let plain_join_state = plain_room.state();

    let plain_invite_state =
        wait_for_invite(&verifier, &plain_room_id, Duration::from_secs(30)).await?;
    let invite_refusal = require_encrypted_invite(&plain_invite_state)
        .expect_err("unencrypted invite must be refused");
    assert_eq!(invite_refusal, Refusal::Unencrypted);
    let verifier_still_invited = verifier
        .get_room(&plain_room_id)
        .map(|r| r.state() == RoomState::Invited)
        .unwrap_or(false);
    let send_refusal = send_gated(&plain_room, "must not send")
        .await
        .expect_err("send in unencrypted room must be refused");
    let read_refusal = read_gated(&plain_room, &plain_event)
        .await
        .expect_err("read in unencrypted room must be refused");
    println!(
        "PROOF5_UNENCRYPTED_REFUSED room={} join_refused={} still_invited={} plain_state={:?} send_refused=\"{}\" read_refused=\"{}\"",
        plain_room_id,
        invite_refusal,
        verifier_still_invited,
        plain_state,
        send_refusal,
        read_refusal
    );
    if !verifier_still_invited {
        bail!("verifier joined an unencrypted room");
    }
    if plain_join_state != RoomState::Joined {
        bail!("bot was expected to be joined to the seeded plain room");
    }

    // ---- Proof 6: SAS verification with both sides scripted ----------------
    let bot_sync = spawn_sync_loop(bot.clone(), "bot");
    let verifier_sync = spawn_sync_loop(verifier.clone(), "verifier");

    let pending_flow: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let pending_flow_handler = pending_flow.clone();
    let expected_bot_id = bot_id.clone();
    let _to_device_handler = verifier.add_event_handler(move |ev: AnyToDeviceEvent| {
        let pending_flow = pending_flow_handler.clone();
        let expected_bot_id = expected_bot_id.clone();
        async move {
            if let AnyToDeviceEvent::KeyVerificationRequest(request) = ev {
                if request.sender == expected_bot_id {
                    *pending_flow.lock().await = Some(request.content.transaction_id.to_string());
                }
            }
        }
    });

    let verifier_device_handle = wait_for_device(
        &bot,
        &verifier_id,
        &verifier_device,
        Duration::from_secs(30),
    )
    .await?;
    let request_bot = verifier_device_handle
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .context("bot requests SAS verification of verifier device")?;
    println!("PROOF6_REQUEST_SENT flow_id={}", request_bot.flow_id());

    let flow_id = {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(flow) = pending_flow.lock().await.clone() {
                break flow;
            }
            if Instant::now() >= deadline {
                bail!("verifier did not receive m.key.verification.request in time");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    println!("PROOF6_REQUEST_RECEIVED flow_id={flow_id}");

    let request_verifier =
        wait_for_request(&verifier, &bot_id, &flow_id, Duration::from_secs(15)).await?;
    request_verifier
        .accept()
        .await
        .context("verifier accepts verification request")?;
    wait_request_ready(&request_bot, Duration::from_secs(30)).await?;
    println!("PROOF6_REQUEST_READY flow_id={flow_id}");

    let sas_bot = request_bot
        .start_sas()
        .await
        .context("bot starts SAS")?
        .ok_or_else(|| anyhow!("start_sas returned None"))?;
    println!("PROOF6_SAS_STARTED flow_id={flow_id}");

    let sas_verifier = {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let VerificationRequestState::Transitioned { verification, .. } =
                request_verifier.state()
            {
                let sas = verification
                    .sas()
                    .ok_or_else(|| anyhow!("verification transitioned to non-SAS"))?;
                break sas;
            }
            if let VerificationRequestState::Cancelled(info) = request_verifier.state() {
                bail!("verification request cancelled: {info:?}");
            }
            if Instant::now() >= deadline {
                bail!("verifier request did not transition to SAS in time");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    sas_verifier
        .accept()
        .await
        .context("verifier accepts SAS")?;
    println!("PROOF6_SAS_ACCEPTED flow_id={flow_id}");

    let (emojis_bot, decimals_bot) =
        wait_sas_emojis(&sas_bot, "bot", Duration::from_secs(30)).await?;
    let (emojis_verifier, decimals_verifier) =
        wait_sas_emojis(&sas_verifier, "verifier", Duration::from_secs(30)).await?;
    if emojis_bot != emojis_verifier || decimals_bot != decimals_verifier {
        bail!("SAS short auth strings differ between the two sides");
    }
    let status = sas_emoji_status(emojis_bot, decimals_bot);
    println!(
        "PROOF6_SAS_EMOJIS symbol_line={:?} description_line={:?} decimals={:?}",
        status.emoji_line, status.description_line, status.decimals
    );
    println!(
        "GATEWAY_STATUS_SAS_EMOJIS {}",
        serde_json::to_string(&status)?
    );

    sas_bot.confirm().await.context("bot confirms SAS")?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    sas_verifier
        .confirm()
        .await
        .context("verifier confirms SAS")?;
    wait_sas_done(&sas_bot, "bot", Duration::from_secs(30)).await?;
    wait_sas_done(&sas_verifier, "verifier", Duration::from_secs(30)).await?;
    println!(
        "PROOF6_SAS_DONE bool={} flow_id={flow_id} bot_state={:?} verifier_state={:?}",
        matches!(sas_bot.state(), SasState::Done { .. }),
        sas_bot.state(),
        sas_verifier.state(),
    );
    if !matches!(sas_bot.state(), SasState::Done { .. })
        || !matches!(sas_verifier.state(), SasState::Done { .. })
    {
        bail!("SAS did not finish on both sides");
    }
    if sas_bot.other_device().device_id() != verifier_device.as_str()
        || sas_verifier.other_device().device_id() != bot_device.as_str()
    {
        bail!("SAS verified the wrong device");
    }

    let bot_sees_verifier_device = wait_for_device(
        &bot,
        &verifier_id,
        &verifier_device,
        Duration::from_secs(15),
    )
    .await?;
    let verifier_sees_bot_device =
        wait_for_device(&verifier, &bot_id, &bot_device, Duration::from_secs(15)).await?;
    println!(
        "PROOF6_VERIFICATION_STATE bot_sees_verifier_verified={} verifier_sees_bot_verified={}",
        bot_sees_verifier_device.is_verified(),
        verifier_sees_bot_device.is_verified()
    );
    if !bot_sees_verifier_device.is_verified() || !verifier_sees_bot_device.is_verified() {
        bail!("device verification state did not become verified after SAS");
    }

    // ---- Proof 4 (after SAS): incoming message now reports Verified ---------
    let second_event = send_gated(&bot_room, "hello encrypted spike #2 after SAS").await?;
    let second = wait_for_message(
        &verifier,
        &captured,
        &room_id,
        "hello encrypted spike #2 after SAS",
        Duration::from_secs(30),
        true,
    )
    .await?;
    let verifier_sees_bot_device_after =
        wait_for_device(&verifier, &bot_id, &bot_device, Duration::from_secs(15)).await?;
    println!(
        "PROOF4_ATTRIBUTION_AFTER_SAS event={} sender={} sender_device={} encryption_info_verification_state={} device_is_verified={}",
        second_event,
        second.sender,
        second.sender_device.as_deref().unwrap_or("<none>"),
        second.verification_state,
        verifier_sees_bot_device_after.is_verified()
    );
    if second.sender != bot_id.as_str()
        || second.sender_device.as_deref() != Some(bot_device.as_str())
        || !verifier_sees_bot_device_after.is_verified()
    {
        bail!(
            "post-SAS attribution wrong: sender={} device={:?} device_is_verified={}",
            second.sender,
            second.sender_device,
            verifier_sees_bot_device_after.is_verified()
        );
    }

    bot_sync.abort();
    verifier_sync.abort();
    println!("SPIKE_SIX_PROOFS_OK");
    Ok(())
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        println!("SPIKE_FAILED error={error:#}");
        std::process::exit(1);
    }
}
