use crate::vault::VaultSession;
use block2::RcBlock;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use std::{ptr::NonNull, sync::Arc};
use tauri::AppHandle;

use crate::publish_os_activity;

pub fn register(app: AppHandle, session: Arc<VaultSession>) {
    let workspace = NSWorkspace::sharedWorkspace();
    let center = workspace.notificationCenter();

    observe(
        &center,
        &workspace,
        unsafe { NSWorkspaceWillSleepNotification },
        "sleep",
        false,
        app.clone(),
        session.clone(),
    );
    observe(
        &center,
        &workspace,
        unsafe { NSWorkspaceDidWakeNotification },
        "sleep",
        true,
        app.clone(),
        session.clone(),
    );
    observe(
        &center,
        &workspace,
        unsafe { NSWorkspaceScreensDidSleepNotification },
        "screen-sleep",
        false,
        app.clone(),
        session.clone(),
    );
    observe(
        &center,
        &workspace,
        unsafe { NSWorkspaceScreensDidWakeNotification },
        "screen-sleep",
        true,
        app.clone(),
        session.clone(),
    );
    observe(
        &center,
        &workspace,
        unsafe { NSWorkspaceSessionDidResignActiveNotification },
        "session-switch",
        false,
        app.clone(),
        session.clone(),
    );
    observe(
        &center,
        &workspace,
        unsafe { NSWorkspaceSessionDidBecomeActiveNotification },
        "session-switch",
        true,
        app,
        session,
    );
}

fn observe(
    center: &NSNotificationCenter,
    workspace: &NSWorkspace,
    name: &'static objc2_foundation::NSNotificationName,
    reason: &'static str,
    active: bool,
    app: AppHandle,
    session: Arc<VaultSession>,
) {
    let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
        publish_os_activity(&app, &session, reason, active);
    });
    // NSWorkspace owns the registered observer block until process teardown.
    unsafe {
        let _ = center.addObserverForName_object_queue_usingBlock(
            Some(name),
            Some(workspace.as_ref()),
            None,
            &callback,
        );
    }
}
