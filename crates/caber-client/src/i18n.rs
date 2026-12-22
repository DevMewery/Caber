use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Deserialize)]
struct LocaleFile {
    code: String,
    name: String,
    #[serde(default)]
    strings: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct I18n {
    pub current: String,
    languages: BTreeMap<String, (String, BTreeMap<String, String>)>,
}

impl Default for I18n {
    fn default() -> Self {
        Self::new("en")
    }
}

impl I18n {
    pub fn new(lang: &str) -> Self {
        let mut languages = BTreeMap::new();
        languages.insert("en".into(), ("English".into(), BTreeMap::new()));
        languages.insert("ru".into(), ("Русский".into(), builtin_ru()));
        languages.insert("de".into(), ("Deutsch".into(), builtin_de()));
        languages.insert("es".into(), ("Español".into(), builtin_es()));
        let current = if languages.contains_key(lang) {
            lang.to_owned()
        } else {
            "en".to_owned()
        };
        Self { current, languages }
    }

    pub fn load_dir(&mut self, dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Ok(file) = toml::from_str::<LocaleFile>(&raw) {
                    if !file.code.trim().is_empty() && !file.name.trim().is_empty() {
                        self.register(file.code, file.name, file.strings);
                    }
                }
            }
        }
    }

    pub fn register(&mut self, code: String, name: String, strings: BTreeMap<String, String>) {
        let entry = self
            .languages
            .entry(code)
            .or_insert_with(|| (name.clone(), BTreeMap::new()));
        if !name.is_empty() {
            entry.0 = name;
        }
        entry.1.extend(strings);
    }

    pub fn set_language(&mut self, code: &str) {
        if self.languages.contains_key(code) {
            self.current = code.to_owned();
        } else {
            self.current = "en".to_owned();
        }
    }

    pub fn available(&self) -> Vec<(String, String)> {
        self.languages
            .iter()
            .map(|(code, (name, _))| (code.clone(), name.clone()))
            .collect()
    }

    pub fn current_name(&self) -> &str {
        self.languages
            .get(&self.current)
            .map_or("English", |(n, _)| n.as_str())
    }

    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        if self.current == "en" {
            return key;
        }
        self.languages
            .get(&self.current)
            .and_then(|(_, map)| map.get(key))
            .map(String::as_str)
            .unwrap_or(key)
    }
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn builtin_ru() -> BTreeMap<String, String> {
    map(&[
        ("Connections", "Соединения"),
        ("Bookmarks", "Закладки"),
        ("Settings", "Настройки"),
        ("Server", "Сервер"),
        ("Connect…  Ctrl+K", "Подключиться…  Ctrl+K"),
        ("Disconnect", "Отключиться"),
        ("Quit", "Выйти"),
        ("Connect to Server", "Подключение к серверу"),
        ("Protocol", "Протокол"),
        ("Server address", "Адрес сервера"),
        ("Nickname", "Никнейм"),
        (
            "Server password (optional)",
            "Пароль сервера (необязательно)",
        ),
        ("Not saved", "Не сохраняется"),
        ("Bookmark name", "Имя закладки"),
        (
            "Leave empty to not save",
            "Оставьте пустым, чтобы не сохранять",
        ),
        (
            "Certificate fingerprint · BLAKE3",
            "Отпечаток сертификата · BLAKE3",
        ),
        ("Open cert.der", "Открыть cert.der"),
        (
            "Prompt for fingerprint on connect",
            "Запросить отпечаток при подключении",
        ),
        ("Connect", "Подключиться"),
        ("Audio & Keys…", "Аудио и клавиши…"),
        ("Identity…", "Ключ (Identity)…"),
        ("Mods & Themes…", "Моды и темы…"),
        ("Language", "Язык"),
        ("Connected", "Подключено"),
        ("Disconnected", "Отключено"),
        ("No audio", "Без аудио"),
        ("Mic muted", "Микрофон выкл"),
        ("Hold PTT", "Удерживать PTT"),
        ("Server", "Сервер"),
        ("Type a message...", "Написать сообщение..."),
        ("Send · Enter", "Отправить · Enter"),
        ("Current Channel", "Текущий канал"),
        ("Use Privilege Key...", "Использовать ключ привилегий..."),
        ("Use Privilege Key…", "Использовать ключ привилегий…"),
        ("Permissions & Groups…", "Права и группы…"),
        ("Ban List…", "Список банов…"),
        ("Whisper List…", "Список шёпота…"),
        ("Channel Files", "Файлы канала"),
        ("Connect to a server", "Подключитесь к серверу"),
        ("No saved bookmarks yet.", "Сохранённых закладок пока нет."),
        ("Mods & Themes", "Моды и темы"),
        ("Reload Mods", "Перезагрузить моды"),
        ("Create Sample Mod", "Создать пример мода"),
        ("Open Mods Folder", "Открыть папку модов"),
        ("No mods installed yet.", "Моды пока не установлены."),
        (
            "Place mod folders with mod.toml in the mods directory.",
            "Поместите папки с mod.toml в директорию модов.",
        ),
        ("Apply", "Применить"),
        ("Close", "Закрыть"),
        ("Client Key · Identity", "Ключ клиента · Identity"),
        ("Copy UID", "Скопировать UID"),
        ("Export copy…", "Экспортировать копию…"),
        ("Open another key…", "Открыть другой ключ…"),
        ("Generate new key", "Создать новый ключ"),
        ("Microphone", "Микрофон"),
        ("Sound", "Звук"),
        ("Away", "Отошёл"),
        ("Whisper ×", "Шёпот ×"),
        ("Reconnect", "Переподключиться"),
        ("Cancel", "Отмена"),
    ])
}

fn builtin_de() -> BTreeMap<String, String> {
    map(&[
        ("Connections", "Verbindungen"),
        ("Bookmarks", "Lesezeichen"),
        ("Settings", "Einstellungen"),
        ("Server", "Server"),
        ("Connect…  Ctrl+K", "Verbinden…  Strg+K"),
        ("Disconnect", "Trennen"),
        ("Quit", "Beenden"),
        ("Connect to Server", "Mit Server verbinden"),
        ("Protocol", "Protokoll"),
        ("Server address", "Serveradresse"),
        ("Nickname", "Spitzname"),
        ("Server password (optional)", "Serverpasswort (optional)"),
        ("Not saved", "Nicht gespeichert"),
        ("Bookmark name", "Lesezeichenname"),
        (
            "Leave empty to not save",
            "Leer lassen, um nicht zu speichern",
        ),
        (
            "Certificate fingerprint · BLAKE3",
            "Zertifikat-Fingerabdruck · BLAKE3",
        ),
        ("Open cert.der", "cert.der öffnen"),
        (
            "Prompt for fingerprint on connect",
            "Fingerabdruck beim Verbinden abfragen",
        ),
        ("Connect", "Verbinden"),
        ("Audio & Keys…", "Audio & Tasten…"),
        ("Identity…", "Identität…"),
        ("Mods & Themes…", "Mods & Themes…"),
        ("Language", "Sprache"),
        ("Connected", "Verbunden"),
        ("Disconnected", "Getrennt"),
        ("No audio", "Kein Audio"),
        ("Mic muted", "Mikrofon stumm"),
        ("Hold PTT", "PTT halten"),
        ("Type a message...", "Nachricht schreiben..."),
        ("Send · Enter", "Senden · Enter"),
        ("Current Channel", "Aktueller Kanal"),
        ("Use Privilege Key...", "Berechtigungsschlüssel nutzen..."),
        ("Use Privilege Key…", "Berechtigungsschlüssel nutzen…"),
        ("Permissions & Groups…", "Rechte & Gruppen…"),
        ("Ban List…", "Bannliste…"),
        ("Whisper List…", "Flüsterliste…"),
        ("Channel Files", "Kanaldateien"),
        ("Connect to a server", "Mit einem Server verbinden"),
        (
            "No saved bookmarks yet.",
            "Noch keine Lesezeichen gespeichert.",
        ),
        ("Mods & Themes", "Mods & Themes"),
        ("Reload Mods", "Mods neu laden"),
        ("Create Sample Mod", "Beispiel-Mod erstellen"),
        ("Open Mods Folder", "Mods-Ordner öffnen"),
        ("No mods installed yet.", "Noch keine Mods installiert."),
        (
            "Place mod folders with mod.toml in the mods directory.",
            "Lege Mod-Ordner mit mod.toml im Mods-Verzeichnis ab.",
        ),
        ("Apply", "Anwenden"),
        ("Close", "Schließen"),
        ("Client Key · Identity", "Client-Schlüssel · Identität"),
        ("Copy UID", "UID kopieren"),
        ("Export copy…", "Kopie exportieren…"),
        ("Open another key…", "Anderen Schlüssel öffnen…"),
        ("Generate new key", "Neuen Schlüssel erstellen"),
        ("Microphone", "Mikrofon"),
        ("Sound", "Ton"),
        ("Away", "Abwesend"),
        ("Whisper ×", "Flüstern ×"),
        ("Reconnect", "Neu verbinden"),
        ("Cancel", "Abbrechen"),
    ])
}

fn builtin_es() -> BTreeMap<String, String> {
    map(&[
        ("Connections", "Conexiones"),
        ("Bookmarks", "Marcadores"),
        ("Settings", "Ajustes"),
        ("Server", "Servidor"),
        ("Connect…  Ctrl+K", "Conectar…  Ctrl+K"),
        ("Disconnect", "Desconectar"),
        ("Quit", "Salir"),
        ("Connect to Server", "Conectar al servidor"),
        ("Protocol", "Protocolo"),
        ("Server address", "Dirección del servidor"),
        ("Nickname", "Apodo"),
        (
            "Server password (optional)",
            "Contraseña del servidor (opcional)",
        ),
        ("Not saved", "No se guarda"),
        ("Bookmark name", "Nombre del marcador"),
        ("Leave empty to not save", "Dejar vacío para no guardar"),
        (
            "Certificate fingerprint · BLAKE3",
            "Huella del certificado · BLAKE3",
        ),
        ("Open cert.der", "Abrir cert.der"),
        (
            "Prompt for fingerprint on connect",
            "Pedir huella al conectar",
        ),
        ("Connect", "Conectar"),
        ("Audio & Keys…", "Audio y teclas…"),
        ("Identity…", "Identidad…"),
        ("Mods & Themes…", "Mods y temas…"),
        ("Language", "Idioma"),
        ("Connected", "Conectado"),
        ("Disconnected", "Desconectado"),
        ("No audio", "Sin audio"),
        ("Mic muted", "Micrófono silenciado"),
        ("Hold PTT", "Mantener PTT"),
        ("Type a message...", "Escribe un mensaje..."),
        ("Send · Enter", "Enviar · Enter"),
        ("Current Channel", "Canal actual"),
        ("Use Privilege Key...", "Usar clave de privilegios..."),
        ("Use Privilege Key…", "Usar clave de privilegios…"),
        ("Permissions & Groups…", "Permisos y grupos…"),
        ("Ban List…", "Lista de bloqueos…"),
        ("Whisper List…", "Lista de susurros…"),
        ("Channel Files", "Archivos del canal"),
        ("Connect to a server", "Conéctate a un servidor"),
        (
            "No saved bookmarks yet.",
            "Aún no hay marcadores guardados.",
        ),
        ("Mods & Themes", "Mods y temas"),
        ("Reload Mods", "Recargar mods"),
        ("Create Sample Mod", "Crear mod de ejemplo"),
        ("Open Mods Folder", "Abrir carpeta de mods"),
        ("No mods installed yet.", "Aún no hay mods instalados."),
        (
            "Place mod folders with mod.toml in the mods directory.",
            "Coloca carpetas con mod.toml en el directorio de mods.",
        ),
        ("Apply", "Aplicar"),
        ("Close", "Cerrar"),
        ("Client Key · Identity", "Clave del cliente · Identidad"),
        ("Copy UID", "Copiar UID"),
        ("Export copy…", "Exportar copia…"),
        ("Open another key…", "Abrir otra clave…"),
        ("Generate new key", "Generar nueva clave"),
        ("Microphone", "Micrófono"),
        ("Sound", "Sonido"),
        ("Away", "Ausente"),
        ("Whisper ×", "Susurro ×"),
        ("Reconnect", "Reconectar"),
        ("Cancel", "Cancelar"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_languages_and_falls_back_to_english() {
        let mut i18n = I18n::new("ru");
        assert_eq!(i18n.t("Connect"), "Подключиться");
        assert_eq!(
            i18n.t("Unknown Untranslated Key"),
            "Unknown Untranslated Key"
        );
        i18n.set_language("de");
        assert_eq!(i18n.t("Connect"), "Verbinden");
        i18n.set_language("en");
        assert_eq!(i18n.t("Connect"), "Connect");
    }
}
