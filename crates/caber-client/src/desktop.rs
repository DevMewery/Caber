use anyhow::Result;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};
use tokio::sync::mpsc::UnboundedSender;

pub const SLOT_PTT: u8 = 1 << 0;
pub const SLOT_MUTE: u8 = 1 << 1;
pub const SLOT_DEAFEN: u8 = 1 << 2;
pub const SLOT_AWAY: u8 = 1 << 3;
pub const SLOT_NEXT: u8 = 1 << 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub ptt: String,
    pub mute: String,
    pub deafen: String,
    pub away: String,
    pub next_server: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            ptt: "F8".into(),
            mute: "Ctrl+Shift+M".into(),
            deafen: "Ctrl+Shift+D".into(),
            away: "Ctrl+Shift+A".into(),
            next_server: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Restore,
    TrayReady,
    Ptt(bool),
    Mute,
    Deafen,
    Away,
    Next,
    Quit,
}

type Tx = UnboundedSender<Action>;
type Bindings = Arc<Mutex<Vec<(HotKey, Action)>>>;

#[derive(Clone)]
pub struct Handle {
    registered: Arc<AtomicU8>,
    reload: Option<Reload>,
}

impl Handle {
    pub fn disabled() -> Self {
        Self {
            registered: Arc::new(AtomicU8::new(0)),
            reload: None,
        }
    }

    pub fn registered_mask(&self) -> u8 {
        self.registered.load(Ordering::Relaxed)
    }

    pub fn update(&self, hotkeys: Hotkeys) {
        if let Some(reload) = &self.reload {
            reload.send(hotkeys);
        }
    }
}

#[derive(Clone)]
enum Reload {
    #[cfg(target_os = "linux")]
    X11(std::sync::mpsc::Sender<Hotkeys>),
    #[cfg(windows)]
    Windows {
        tid: Arc<std::sync::atomic::AtomicU32>,
        pending: Arc<Mutex<Option<Hotkeys>>>,
    },
}

impl Reload {
    fn send(&self, hotkeys: Hotkeys) {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11(tx) => {
                let _ = tx.send(hotkeys);
            }
            #[cfg(windows)]
            Self::Windows { tid, pending } => {
                if let Ok(mut slot) = pending.lock() {
                    *slot = Some(hotkeys);
                }
                let id = tid.load(Ordering::Acquire);
                if id != 0 {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
                    // SAFETY: PostThreadMessageW with a valid thread ID and WM_APP+1 is safe.
                    unsafe {
                        PostThreadMessageW(id, WM_APP + 1, 0, 0);
                    }
                }
            }
        }
    }
}

const MENU: [(&str, Action); 6] = [
    ("Show Caber", Action::Restore),
    ("Toggle microphone", Action::Mute),
    ("Toggle sound", Action::Deafen),
    ("Toggle away", Action::Away),
    ("Next server", Action::Next),
    ("Quit", Action::Quit),
];

fn register_bindings(
    manager: &GlobalHotKeyManager,
    active: &mut Vec<HotKey>,
    shared: &Bindings,
    mask: &Arc<AtomicU8>,
    hotkeys: &Hotkeys,
) {
    if !active.is_empty() {
        let _ = manager.unregister_all(active);
        active.clear();
    }
    let mut bindings: Vec<(HotKey, Action)> = Vec::new();
    let mut bits: u8 = 0;
    let specs = [
        (&hotkeys.ptt, Action::Ptt(true), SLOT_PTT),
        (&hotkeys.mute, Action::Mute, SLOT_MUTE),
        (&hotkeys.deafen, Action::Deafen, SLOT_DEAFEN),
        (&hotkeys.away, Action::Away, SLOT_AWAY),
        (&hotkeys.next_server, Action::Next, SLOT_NEXT),
    ];
    for (spec, act, bit) in specs {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(hk) = trimmed.parse::<HotKey>() else {
            eprintln!("Invalid hotkey ignored: {trimmed}");
            continue;
        };
        if bindings
            .iter()
            .any(|(existing, _)| existing.id() == hk.id())
        {
            continue;
        }
        match manager.register(hk) {
            Ok(()) => {
                active.push(hk);
                bindings.push((hk, act));
                bits |= bit;
            }
            Err(e) => {
                eprintln!("Hotkey {trimmed} unavailable: {e}");
            }
        }
    }
    if let Ok(mut guard) = shared.lock() {
        *guard = bindings;
    }
    mask.store(bits, Ordering::Relaxed);
}

fn init_manager(
    tx: Tx,
    hotkeys: &Hotkeys,
    mask: Arc<AtomicU8>,
) -> Result<(GlobalHotKeyManager, Vec<HotKey>, Bindings)> {
    let manager = GlobalHotKeyManager::new()?;
    let shared: Bindings = Arc::new(Mutex::new(Vec::new()));
    let mut active = Vec::new();
    register_bindings(&manager, &mut active, &shared, &mask, hotkeys);
    let handler_bindings = Arc::clone(&shared);
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let down = event.state == HotKeyState::Pressed;
        let Ok(bindings) = handler_bindings.lock() else {
            return;
        };
        for &(hk, act) in bindings.iter() {
            if event.id == hk.id() {
                match act {
                    Action::Ptt(_) => {
                        let _ = tx.send(Action::Ptt(down));
                    }
                    other if down => {
                        let _ = tx.send(other);
                    }
                    _ => {}
                }
                break;
            }
        }
    }));
    Ok((manager, active, shared))
}

#[cfg(target_os = "linux")]
struct Tray(Tx);
#[cfg(target_os = "linux")]
impl ksni::Tray for Tray {
    fn activate(&mut self, _: i32, _: i32) {
        let _ = self.0.send(Action::Restore);
    }
    fn id(&self) -> String {
        "caber".into()
    }
    fn title(&self) -> String {
        "Caber".into()
    }
    fn icon_name(&self) -> String {
        "audio-headset".into()
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        MENU.into_iter()
            .map(|(label, action)| {
                ksni::menu::StandardItem {
                    label: label.into(),
                    activate: Box::new(move |this: &mut Self| {
                        let _ = this.0.send(action);
                    }),
                    ..Default::default()
                }
                .into()
            })
            .collect()
    }
}

#[cfg(target_os = "linux")]
async fn portal(tx: &Tx, hotkeys: &Hotkeys, mask: &Arc<AtomicU8>) -> Result<()> {
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
    use futures_util::StreamExt;
    let api = GlobalShortcuts::new().await?;
    let session = api.create_session().await?;
    let mut pressed = api.receive_activated().await?;
    let mut released = api.receive_deactivated().await?;
    let mut closed = session.receive_closed().await?;
    let mut wanted = vec![
        NewShortcut::new("cb-ptt", "Caber: push-to-talk").preferred_trigger(hotkeys.ptt.as_str()),
        NewShortcut::new("cb-mute", "Caber: mute microphone")
            .preferred_trigger(hotkeys.mute.as_str()),
        NewShortcut::new("cb-deafen", "Caber: deafen sound")
            .preferred_trigger(hotkeys.deafen.as_str()),
        NewShortcut::new("cb-away", "Caber: toggle away").preferred_trigger(hotkeys.away.as_str()),
    ];
    if !hotkeys.next_server.trim().is_empty() {
        wanted.push(
            NewShortcut::new("cb-next", "Caber: next server")
                .preferred_trigger(hotkeys.next_server.as_str()),
        );
    }
    let existing = api.list_shortcuts(&session).await?.response()?;
    if existing.shortcuts().is_empty() {
        api.bind_shortcuts(&session, &wanted, None)
            .await?
            .response()?;
    }
    mask.store(
        SLOT_PTT | SLOT_MUTE | SLOT_DEAFEN | SLOT_AWAY | SLOT_NEXT,
        Ordering::Relaxed,
    );
    loop {
        tokio::select! {
            biased;
            _=closed.next()=>break,
            p=pressed.next()=>{
                let Some(p)=p else{break};
                let action=match p.shortcut_id(){
                    "cb-ptt"=>Action::Ptt(true),
                    "cb-mute"=>Action::Mute,
                    "cb-deafen"=>Action::Deafen,
                    "cb-away"=>Action::Away,
                    "cb-next"=>Action::Next,
                    _=>continue
                };
                tx.send(action)?;
            }
            p=released.next()=>{
                let Some(p)=p else{break};
                if p.shortcut_id()=="cb-ptt"{tx.send(Action::Ptt(false))?;}
            }
        }
    }
    mask.store(0, Ordering::Relaxed);
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn start(tx: Tx, hotkeys: Hotkeys) -> Handle {
    use ksni::TrayMethods;
    let tray = Tray(tx.clone());
    let ready = tx.clone();
    tokio::spawn(async move {
        match tray.spawn().await {
            Ok(handle) => {
                let _ = ready.send(Action::TrayReady);
                std::future::pending::<()>().await;
                drop(handle);
            }
            Err(e) => eprintln!("Tray unavailable: {e}"),
        }
    });
    let registered = Arc::new(AtomicU8::new(0));
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let mask = Arc::clone(&registered);
        tokio::spawn(async move {
            if let Err(e) = portal(&tx, &hotkeys, &mask).await {
                eprintln!("GlobalShortcuts: {e:#}");
            }
            mask.store(0, Ordering::Relaxed);
            let _ = tx.send(Action::Ptt(false));
        });
        Handle {
            registered,
            reload: None,
        }
    } else if std::env::var_os("DISPLAY").is_some() {
        let (reload_tx, reload_rx) = std::sync::mpsc::channel::<Hotkeys>();
        let mask = Arc::clone(&registered);
        std::thread::spawn(
            move || match init_manager(tx, &hotkeys, Arc::clone(&mask)) {
                Ok((manager, mut active, shared)) => {
                    while let Ok(next) = reload_rx.recv() {
                        register_bindings(&manager, &mut active, &shared, &mask, &next);
                    }
                }
                Err(e) => eprintln!("X11 hotkeys: {e:#}"),
            },
        );
        Handle {
            registered,
            reload: Some(Reload::X11(reload_tx)),
        }
    } else {
        Handle {
            registered,
            reload: None,
        }
    }
}

#[cfg(windows)]
fn tray(tx: Tx) -> Result<tray_icon::TrayIcon> {
    use tray_icon::{
        Icon, TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem},
    };
    let menu = Menu::new();
    let mut actions = Vec::new();
    for (label, action) in MENU {
        let item = MenuItem::new(label, true, None);
        actions.push((item.id().clone(), action));
        menu.append(&item)?;
    }
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some((_, a)) = actions.iter().find(|(id, _)| id == &event.id) {
            let _ = tx.send(*a);
        }
    }));
    let mut icon = Vec::new();
    for y in 0i32..32 {
        for x in 0i32..32 {
            let h = [4, 8, 12, 6, 9, 3][(x / 5).min(5) as usize];
            icon.extend_from_slice(if (y - 16).abs() < h && x % 5 < 3 {
                &[198, 240, 222, 255]
            } else {
                &[39, 114, 194, 255]
            });
        }
    }
    Ok(TrayIconBuilder::new()
        .with_tooltip("Caber")
        .with_icon(Icon::from_rgba(icon, 32, 32)?)
        .with_menu(Box::new(menu))
        .build()?)
}

#[cfg(windows)]
pub fn start(tx: Tx, hotkeys: Hotkeys) -> Handle {
    let registered = Arc::new(AtomicU8::new(0));
    let tid = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let pending: Arc<Mutex<Option<Hotkeys>>> = Arc::new(Mutex::new(None));
    let t_mask = Arc::clone(&registered);
    let t_tid = Arc::clone(&tid);
    let t_pending = Arc::clone(&pending);
    std::thread::spawn(move || {
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, MSG, TranslateMessage, WM_APP,
        };
        // SAFETY: GetCurrentThreadId has no preconditions.
        t_tid.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        let tray = tray(tx.clone());
        if tray.is_ok() {
            let _ = tx.send(Action::TrayReady);
        }
        let mut keys = init_manager(tx.clone(), &hotkeys, Arc::clone(&t_mask)).ok();
        if let Err(e) = &tray {
            eprintln!("Tray: {e:#}");
        }
        // SAFETY: this thread owns both hidden windows. MSG lives throughout
        // the dispatch and is read only after a successful GetMessageW.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_APP + 1 {
                    if let (Some((manager, active, shared)), Ok(mut slot)) =
                        (&mut keys, t_pending.lock())
                    {
                        if let Some(next) = slot.take() {
                            register_bindings(manager, active, shared, &t_mask, &next);
                        }
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        t_mask.store(0, Ordering::Relaxed);
        let _ = tx.send(Action::Ptt(false));
    });
    Handle {
        registered,
        reload: Some(Reload::Windows { tid, pending }),
    }
}
