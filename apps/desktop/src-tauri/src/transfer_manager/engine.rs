use log::{error, info};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, State};

use super::receiver::TransferReceiver;
use super::security::get_default_receive_dir;
use super::sender::send_files_over_tcp;

pub struct AuthorizationResponse {
    pub accept: bool,
    pub trust_device: bool,
}

pub struct TransferState {
    pub receiver: Mutex<Option<TransferReceiver>>,
    pub active_cancellations: Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub pending_authorizations:
        Mutex<HashMap<String, tokio::sync::oneshot::Sender<AuthorizationResponse>>>,
}

impl Default for TransferState {
    fn default() -> Self {
        Self {
            receiver: Mutex::new(None),
            active_cancellations: Mutex::new(HashMap::new()),
            pending_authorizations: Mutex::new(HashMap::new()),
        }
    }
}

#[tauri::command]
pub fn respond_transfer_request(
    state: State<'_, TransferState>,
    session_id: String,
    accept: bool,
    trust_device: bool,
) -> Result<(), String> {
    let mut pending = state
        .pending_authorizations
        .lock()
        .map_err(|e| e.to_string())?;
    if let Some(sender) = pending.remove(&session_id) {
        let _ = sender.send(AuthorizationResponse {
            accept,
            trust_device,
        });
        Ok(())
    } else {
        Err(format!(
            "No pending transfer authorization request for session {session_id}"
        ))
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn send_files(
    app: AppHandle,
    state: State<'_, TransferState>,
    session_id: Option<String>,
    peer_address: String,
    peer_port: u16,
    local_uuid: String,
    local_device_name: String,
    file_paths: Vec<String>,
) -> Result<String, String> {
    let cancel_flag = Arc::new(AtomicBool::new(false));

    let target_session_id = session_id.unwrap_or_else(|| format!("tx-{}", uuid::Uuid::new_v4()));
    {
        let mut cancellations = state
            .active_cancellations
            .lock()
            .map_err(|e| e.to_string())?;
        cancellations.insert(target_session_id.clone(), Arc::clone(&cancel_flag));
    }

    let cancel_flag_clone = Arc::clone(&cancel_flag);
    let result_cancel = Arc::clone(&cancel_flag);
    let session_id_param = target_session_id.clone();

    let result = tauri::async_runtime::spawn_blocking(move || {
        send_files_over_tcp(
            &app,
            &peer_address,
            peer_port,
            &local_uuid,
            &local_device_name,
            file_paths,
            cancel_flag_clone,
            Some(session_id_param),
        )
    })
    .await
    .unwrap_or_else(|e| Err(format!("Transfer task failed to join: {e}")));

    {
        let mut cancellations = state
            .active_cancellations
            .lock()
            .map_err(|e| e.to_string())?;
        cancellations.remove(&target_session_id);
    }

    if let Err(reason) = &result {
        error!("[Sender] TRANSFER_FAILED session={target_session_id}: {reason}");
    }
    if result.is_err() && result_cancel.load(Ordering::Relaxed) {
        Err("Transfer cancelled by user".to_string())
    } else {
        result
    }
}

#[tauri::command]
pub fn cancel_transfer(state: State<'_, TransferState>, session_id: String) -> Result<(), String> {
    let cancellations = state
        .active_cancellations
        .lock()
        .map_err(|e| e.to_string())?;
    if let Some(flag) = cancellations.get(&session_id) {
        flag.store(true, Ordering::Relaxed);
        info!("[Engine] Cancel requested for session {session_id}");
        Ok(())
    } else {
        Ok(())
    }
}

#[tauri::command]
pub fn get_receive_dir() -> Result<String, String> {
    let dir = get_default_receive_dir()?;
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
pub fn get_receiver_port(state: State<'_, TransferState>) -> Result<u16, String> {
    let receiver = state.receiver.lock().map_err(|e| e.to_string())?;
    receiver
        .as_ref()
        .map(|r| r.port())
        .ok_or_else(|| "TCP receiver not initialized".to_string())
}

#[tauri::command]
pub fn open_received_file(path: String) -> Result<(), String> {
    let target = std::path::Path::new(&path);
    if !target.exists() {
        return Err(format!("File does not exist: {path}"));
    }

    let receive_dir = get_default_receive_dir()?;
    if !target.starts_with(&receive_dir) {
        return Err(format!(
            "Security alert: path {:?} is outside receive directory {:?}",
            target, receive_dir
        ));
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to launch file on macOS: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &path])
            .spawn()
            .map_err(|e| format!("Failed to launch file on Windows: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to launch file on Linux: {e}"))?;
        Ok(())
    }
}
