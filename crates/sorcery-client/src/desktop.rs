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
    ("Показать SorceryVoice", Action::Restore),
    ("Микрофон: вкл / выкл", Action::Mute),
    ("Звук: вкл / выкл", Action::Deafen),
    ("Следующий сервер", Action::Next),
    ("Выйти", Action::Quit),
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
        "sorcery-voice".into()
    }
    fn title(&self) -> String {
        "SorceryVoice".into()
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
        NewShortcut::new("sv-ptt", "SorceryVoice: говорить").preferred_trigger(ptt),
        NewShortcut::new("sv-mute", "SorceryVoice: микрофон").preferred_trigger("CTRL+SHIFT+m"),
        NewShortcut::new("sv-deafen", "SorceryVoice: звук").preferred_trigger("CTRL+SHIFT+d"),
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
                let action=match p.shortcut_id(){"sv-ptt"=>Action::Ptt(true),"sv-mute"=>Action::Mute,"sv-deafen"=>Action::Deafen,_=>continue};
                tx.send(action)?;
            }
            p=released.next()=>{
                let Some(p)=p else{break};
                if p.shortcut_id()=="sv-ptt"{tx.send(Action::Ptt(false))?;}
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
            Err(e) => eprintln!("Трей недоступен: {e}"),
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
                &[240, 236, 255, 255]
            } else {
                &[139, 92, 246, 255]
            });
        }
    }
    Ok(TrayIconBuilder::new()
        .with_tooltip("SorceryVoice")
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
            eprintln!("Трей: {e:#}");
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
