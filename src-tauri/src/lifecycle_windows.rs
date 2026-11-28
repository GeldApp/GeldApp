use crate::{publish_os_activity, vault::VaultSession};
use std::sync::Arc;
use tauri::{AppHandle, WebviewWindow};
use windows_sys::Win32::{
    System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, WM_NCDESTROY, WM_POWERBROADCAST,
            WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
        },
    },
};

const SUBCLASS_ID: usize = 0x4745_4c44;

struct LifecycleHook {
    app: AppHandle,
    session: Arc<VaultSession>,
}

pub fn register(
    window: &WebviewWindow,
    app: AppHandle,
    session: Arc<VaultSession>,
) -> Result<(), String> {
    let hwnd = window
        .hwnd()
        .map_err(|_| {
            "Could not access the native app window for session notifications".to_string()
        })?
        .0;
    let reference = Box::into_raw(Box::new(LifecycleHook { app, session })) as usize;
    unsafe {
        if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) == 0 {
            drop(Box::from_raw(reference as *mut LifecycleHook));
            return Err("Could not register Windows session lock notifications".into());
        }
        if SetWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID, reference) == 0 {
            let _ = WTSUnRegisterSessionNotification(hwnd);
            drop(Box::from_raw(reference as *mut LifecycleHook));
            return Err("Could not register Windows power notifications".into());
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    _subclass_id: usize,
    reference: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    let hook = &*(reference as *const LifecycleHook);
    match message {
        WM_WTSSESSION_CHANGE if wparam as u32 == WTS_SESSION_LOCK => {
            publish_os_activity(&hook.app, &hook.session, "session-lock", false);
        }
        WM_WTSSESSION_CHANGE if wparam as u32 == WTS_SESSION_UNLOCK => {
            publish_os_activity(&hook.app, &hook.session, "session-lock", true);
        }
        WM_POWERBROADCAST if wparam as u32 == PBT_APMSUSPEND => {
            publish_os_activity(&hook.app, &hook.session, "sleep", false);
        }
        WM_POWERBROADCAST if wparam as u32 == PBT_APMRESUMEAUTOMATIC => {
            publish_os_activity(&hook.app, &hook.session, "sleep", true);
        }
        WM_NCDESTROY => {
            let _ = WTSUnRegisterSessionNotification(hwnd);
            let _ = RemoveWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID);
            let result = DefSubclassProc(hwnd, message, wparam, lparam);
            drop(Box::from_raw(reference as *mut LifecycleHook));
            return result;
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}
