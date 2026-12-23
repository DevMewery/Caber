use super::*;
use jni::{
    JNIEnv, JavaVM,
    objects::{JClass, JObject, JString},
    sys::jboolean,
};
use std::sync::Mutex;

thread_local! {
    pub static ACTIVITY: std::cell::OnceCell<android_activity::AndroidApp> = const {std::cell::OnceCell::new()};
}

#[derive(Default)]
struct Pending {
    client: Option<(egui::Context, mpsc::UnboundedSender<Cmd>)>,
    audio: i32,
    edit: Option<(i32, String, bool)>,
}

static EVENTS: Mutex<Pending> = Mutex::new(Pending {
    client: None,
    audio: 0,
    edit: None,
});

fn notify(update: impl FnOnce(&mut Pending)) {
    let ctx = {
        let Ok(mut events) = EVENTS.lock() else {
            return;
        };
        update(&mut events);
        events.client.as_ref().map(|c| c.0.clone())
    };
    if let Some(ctx) = ctx {
        ctx.request_repaint();
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_mewery_caber_CaberActivity_audioState(
    _: JNIEnv,
    _: JClass,
    state: i32,
) {
    notify(|e| {
        e.audio = state;
        if let Some((_, tx)) = &e.client {
            let _ = tx.send(Cmd::Lifecycle(state));
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_mewery_caber_CaberActivity_edited(
    mut env: JNIEnv,
    _: JClass,
    field: i32,
    value: JString,
    send: jboolean,
) {
    if let Ok(text) = env.get_string(&value) {
        notify(|e| e.edit = Some((field, text.into(), send != 0)));
    }
}

pub fn register(ctx: egui::Context, tx: mpsc::UnboundedSender<Cmd>) {
    let mut events = EVENTS.lock().unwrap();
    let _ = tx.send(Cmd::Lifecycle(events.audio));
    events.client = Some((ctx, tx));
}

pub fn unregister() {
    *EVENTS.lock().unwrap() = Pending::default();
}

pub fn drain() -> Option<(i32, String, bool)> {
    EVENTS.lock().unwrap().edit.take()
}

pub fn invoke(editor: Option<(i32, &str)>) -> anyhow::Result<()> {
    let android = ACTIVITY
        .with(|a| a.get().cloned())
        .ok_or_else(|| anyhow::anyhow!("Activity unavailable"))?;
    // Android owns the VM and activity global reference for android_main's lifetime.
    let vm = unsafe { JavaVM::from_raw(android.vm_as_ptr().cast())? };
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(android.activity_as_ptr().cast()) };
    env.with_local_frame(8, |env| -> jni::errors::Result<()> {
        if let Some((field, value)) = editor {
            let initial = env.new_string(value)?;
            env.call_method(
                &activity,
                "edit",
                "(ILjava/lang/String;)V",
                &[field.into(), (&initial).into()],
            )?;
        } else {
            env.call_method(&activity, "requestMic", "()V", &[])?;
        }
        Ok(())
    })?;
    Ok(())
}
