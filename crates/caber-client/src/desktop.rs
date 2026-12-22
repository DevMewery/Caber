use anyhow::Result;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Restore,
    TrayReady,
    Ptt(bool),
    Mute,
    Deafen,
    Next,
    Quit,
}
type Tx = UnboundedSender<Action>;
const MENU: [(&str, Action); 5] = [
    ("Show Caber", Action::Restore),
    ("Toggle microphone", Action::Mute),
    ("Toggle sound", Action::Deafen),
    ("Next server", Action::Next),
    ("Quit", Action::Quit),
];
fn keys(tx: Tx, ptt: &str) -> Result<GlobalHotKeyManager> {
    let manager = GlobalHotKeyManager::new()?;
    let keys: [HotKey; 3] = [
        ptt.parse()?,
        "Ctrl+Shift+M".parse()?,
        "Ctrl+Shift+D".parse()?,
    ];
    manager.register_all(&keys)?;
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let down = event.state == HotKeyState::Pressed;
        if event.id == keys[0].id() {
            let _ = tx.send(Action::Ptt(down));
        } else if down && event.id == keys[1].id() {
            let _ = tx.send(Action::Mute);
        } else if down && event.id == keys[2].id() {
            let _ = tx.send(Action::Deafen);
        }
    }));
    Ok(manager)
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
async fn portal(tx: &Tx, ptt: &str) -> Result<()> {
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
    use futures_util::StreamExt;
    let api = GlobalShortcuts::new().await?;
    let session = api.create_session().await?;
    let mut pressed = api.receive_activated().await?;
    let mut released = api.receive_deactivated().await?;
    let mut closed = session.receive_closed().await?;
    let wanted = [
        NewShortcut::new("cb-ptt", "Caber: push-to-talk").preferred_trigger(ptt),
        NewShortcut::new("cb-mute", "Caber: mute microphone").preferred_trigger("CTRL+SHIFT+m"),
        NewShortcut::new("cb-deafen", "Caber: deafen sound").preferred_trigger("CTRL+SHIFT+d"),
    ];
    let existing = api.list_shortcuts(&session).await?.response()?;
    if existing.shortcuts().is_empty() {
        api.bind_shortcuts(&session, &wanted, None)
            .await?
            .response()?;
    }
    loop {
        tokio::select! {
            biased;
            _=closed.next()=>break,
            p=pressed.next()=>{
                let Some(p)=p else{break};
                let action=match p.shortcut_id(){"cb-ptt"=>Action::Ptt(true),"cb-mute"=>Action::Mute,"cb-deafen"=>Action::Deafen,_=>continue};
                tx.send(action)?;
            }
            p=released.next()=>{
                let Some(p)=p else{break};
                if p.shortcut_id()=="cb-ptt"{tx.send(Action::Ptt(false))?;}
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn start(tx: Tx, ptt: String) {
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
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        tokio::spawn(async move {
            if let Err(e) = portal(&tx, &ptt).await {
                eprintln!("GlobalShortcuts: {e:#}");
            }
            let _ = tx.send(Action::Ptt(false));
        });
    } else if std::env::var_os("DISPLAY").is_some() {
        std::thread::spawn(move || match keys(tx, &ptt) {
            Ok(_manager) => loop {
                std::thread::park();
            },
            Err(e) => eprintln!("X11 hotkeys: {e:#}"),
        });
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
pub fn start(tx: Tx, ptt: String) {
    std::thread::spawn(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, MSG, TranslateMessage,
        };
        let tray = tray(tx.clone());
        if tray.is_ok() {
            let _ = tx.send(Action::TrayReady);
        }
        let keys = keys(tx.clone(), &ptt);
        if let Err(e) = &tray {
            eprintln!("Tray: {e:#}");
        }
        if let Err(e) = &keys {
            eprintln!("Hotkeys: {e:#}");
        }
        // SAFETY: this thread owns both hidden windows. MSG lives throughout
        // the dispatch and is read only after a successful GetMessageW.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = tx.send(Action::Ptt(false));
    });
}
