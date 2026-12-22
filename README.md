<div align="center">

# SorceryVoice

**Голосовая связь для команд на собственном сервере**

[![CI](https://github.com/DevMewery/SorceryVoice/actions/workflows/ci.yml/badge.svg)](https://github.com/DevMewery/SorceryVoice/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-2024-333642?style=flat-square&logo=rust)
![Platforms](https://img.shields.io/badge/Windows%20%7C%20Linux-x86__64-7043ce?style=flat-square)
![Voice](https://img.shields.io/badge/Opus-QUIC-097556?style=flat-square)
![Version](https://img.shields.io/badge/version-0.1.0-333642?style=flat-square)

[Быстрый старт](#первый-разговор) · [Установка на VPS](#сервер-на-linuxvps) · [Сборка](#сборка-из-исходников) · [Замеры](PERFORMANCE.md)

![Клиент SorceryVoice: дерево голосовых каналов, участники, сведения о сервере и чат](SorceryVoice.png)

</div>

Запустите сервер для друзей, гильдии или рабочей команды на своём ПК или VPS.
Участники подключаются по адресу сервера. Вы управляете каналами, правами
и резервными копиями, а данные остаются на вашей машине.

## Возможности

| | |
|---|---|
| **Голос** | Opus, шумоподавление RNNoise, передача по клавише или по голосу, шёпот и отдельная громкость для каждого собеседника. |
| **Несколько серверов** | Слушайте до 16 подключений одновременно. Микрофон передаёт звук только на активную вкладку. |
| **Общение** | Дерево каналов, общий и личный чат, обмен файлами и закладки. |
| **Управление** | Четыре шаблона сервера, группы, права, блокировки и перенос профилей через `.sorcerybak`. |
| **Подключение** | QUIC и TLS 1.3, проверка отпечатка сертификата и идентификация клиента по ключу Ed25519. |

Все три приложения написаны на Rust. В клиенте и менеджере используется
нативный интерфейс egui. Сервер можно запускать без рабочего стола.
У SorceryVoice собственный протокол, несовместимый с TeamSpeak.

## Что запускать

| Программа | Назначение | Документация |
|---|---|---|
| `sorcery-client` | Голос, шёпот, чаты, файлы, каналы, группы и модерация | [Клиент](CLIENT.md) |
| `sorcery-server-manager` | Профили, запуск, настройки, ключи, статистика, резервные копии | [Менеджер](MANAGER.md) |
| `sorcery-server` | Отдельный процесс без графики и аудиоустройств, со встроенной SQLite | [Сервер](SERVER.md) |

Для домашнего ПК выбирайте `windows-x64` или `linux-x64`. Для Linux без
графики — `vps-linux-x64` с консольным менеджером или `server-linux-x64`
только с сервером. [Состав архивов и проверка SHA-256](#архивы).

Готовые сборки доступны в разделе **Artifacts** успешного [запуска GitHub Actions](https://github.com/DevMewery/SorceryVoice/actions/workflows/ci.yml). Для скачивания войдите в GitHub.

## Первый разговор

1. Распакуйте настольный ZIP. Оставьте менеджер и сервер в одном каталоге.
   На Windows запускайте файлы с расширением `.exe`, на Linux — `./имя-программы`.
2. Запустите `sorcery-server-manager`. В мастере укажите новую папку профиля,
   имя и шаблон сервера. Для первого запуска подойдёт `friends`, UDP-порт `9987`.
   Сохраните выданный одноразовый ключ ServerAdmin. Нажмите **Start**.
3. Откройте `sorcery-client`, нажмите **Ctrl+K**, укажите `127.0.0.1:9987`
   и никнейм. Нажмите **Открыть cert.der** и выберите публичный сертификат из
   папки профиля. При удалённом подключении можно сверить BLAKE3 этого файла
   с администратором по независимому каналу. Отпечаток — не SHA-256 архива.
4. Нажмите **Подключиться**. Для получения прав администратора выберите
   **Сервер → Использовать ключ привилегий** и введите сохранённый ключ.
   Обычным участникам достаточно адреса, проверенного отпечатка и пароля,
   если он установлен.
5. Дважды щёлкните нужный канал. Удерживайте **F8** для передачи голоса.
   **Ctrl+Shift+M** переключает микрофон, **Ctrl+Shift+D** — звук.
   В **Настройки → Аудио и клавиши** доступны устройства, активация голосом
   и шумоподавление. Для проверки с двух клиентов нужны разные Identity.

По умолчанию клиент и менеджер рисуют интерфейс напрямую в буфер окна
через `softbuffer`, без контекста OpenGL. На системах с аппаратным ускорением
для сравнения доступен прежний режим eframe: `SORCERY_RENDERER=gl ./sorcery-client`
или `$env:SORCERY_RENDERER='gl'` в PowerShell до запуска приложения.
В Linux для графики нужен X11 или Wayland; для системного
выбора файлов — XDG Desktop Portal, для трея — StatusNotifierWatcher.
В Wayland глобальным клавишам нужен портал GlobalShortcuts. Можно запустить
клиент с `--no-desktop` без трея и глобальных сочетаний или с `--no-audio`
без открытия устройств. Параметр `--gui` сохраняет графический режим при
передаче адреса в командной строке.

## Сервер на Linux/VPS

В архиве `vps-linux-x64` есть сервер и текстовый менеджер. Запускайте их
от обычного пользователя. Следующий пример создаёт профиль один раз:

```bash
ROOT="$HOME/servers/friends"
mkdir -p "$HOME/servers"
./sorcery-server-manager --cli --root "$ROOT" init --yes --preset friends --name Friends --port 9987 --slots 32
./sorcery-server-manager --cli --root "$ROOT" start
./sorcery-server-manager --cli --root "$ROOT" status
```

Для доступа из интернета разрешите **входящий UDP 9987** или выбранный порт
в брандмауэре ОС и панели провайдера. За NAT перенаправьте его на адрес
сервера. TCP-порт Admin IPC остаётся на loopback. У разных запущенных
профилей должны быть разные UDP-порты. Закрытие менеджера не останавливает
сервер. Для штатной остановки:

```bash
./sorcery-server-manager --cli --root "$ROOT" stop
```

Архив `server-linux-x64` содержит только сервер и документацию.
При прямом запуске создайте отдельный профиль через `sorcery-server init`,
затем запустите `sorcery-server run` с тем же `--root`. Примеры, параметры
и схема хранения приведены в [SERVER.md](SERVER.md).

## Данные и обновление

| ОС | Конфигурация | Данные |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/sorceryvoice` или `~/.config/sorceryvoice` | `$XDG_DATA_HOME/sorceryvoice` или `~/.local/share/sorceryvoice` |
| Windows | `%APPDATA%\SorceryVoice` | `%APPDATA%\SorceryVoice` |

`default.sorceryid` — секретный ключ пользователя. `client.toml` хранит
закладки и громкость, `audio.toml` — настройки звука, `manager.toml` —
перечень профилей. Профиль сервера по умолчанию: `servers/default` внутри
каталога данных. Параметр `--root` задаёт отдельный путь.

Перед обновлением экспортируйте профиль через менеджер в новый
`.sorcerybak`, остановите сервер, замените бинарники комплектом и проверьте
`status` после запуска. Для отката используйте прежние бинарники и импорт
копии в новый каталог. Копии содержат секреты. Из файлов профиля участникам
можно передавать публичный `cert.der`; храните `key.der` и `admin.key` у себя.
Подробности: [резервные копии и автозапуск](MANAGER.md).

## Сборка из исходников

Rust edition 2024, минимальная версия Rust в workspace — 1.85. Используйте
актуальный stable и поставляемый `Cargo.lock`. Профиль `release` включает
fat LTO, одну единицу кодогенерации и удаление отладочных символов. Первый
запуск Cargo загружает зависимости. Rust и компилятор C нужны даже для
отдельного сервера. SQLite и Opus собираются из исходников зависимостей.

### Linux x86_64 GNU

Для Ubuntu 24.04 с установленным Rust:

```bash
sudo apt-get update
sudo apt-get install -y build-essential cmake pkg-config clang libclang-dev \
  libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libpulse-dev \
  libx11-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev zip unzip python3
./build.sh
```

Для сборки `server` и `vps` не нужны заголовки графики и аудио.
Установите `build-essential`, `zip`, `ca-certificates` и Rust; для проверки
архивов также нужны `unzip` и `python3`. Linux-бинарники динамически связаны
с системной glibc. При несовместимой версии glibc соберите на целевой ОС.

### Windows x64 MSVC

Установите Rust через rustup, Visual Studio 2022 Build Tools с компонентами
«Разработка классических приложений на C++», MSVC x64 и Windows SDK,
CMake в `PATH` и PowerShell 7. Запустите из корня проекта в PowerShell 7:

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc
rustup override set stable-x86_64-pc-windows-msvc
.\build.ps1
```

Скрипт собирает все три EXE. Клиент и графический менеджер в release
используют подсистему Windows, сервер остаётся консольным приложением.

### Кросс-сборка Windows из Linux

Альтернативный путь: Rust с целью `x86_64-pc-windows-gnullvm`, CMake и
[llvm-mingw UCRT](https://github.com/mstorsjo/llvm-mingw/releases) для
Linux x86_64. Используйте архив llvm-mingw с `libunwind.a` и добавьте его
`bin` в начало `PATH`. Пример для версии 20261215:

```bash
rustup target add x86_64-pc-windows-gnullvm
export PATH="$HOME/llvm-mingw-20261215-ucrt-ubuntu-22.04-x86_64/bin:$PATH"
./build.sh windows
```

Скрипт сам находит статический `libunwind.a` и передаёт флаги линковки
каждой из трёх программ. Путь вывода для кросс-сборки — `target/sv-cross`.
Настольная сборка Linux использует `target/x86_64-unknown-linux-gnu/release`,
VPS — `target/vps/x86_64-unknown-linux-gnu/release`. Цель задаётся явно,
чтобы настройки Cargo пользователя не меняли содержимое архива.

### Архивы

Все скрипты кладут в `dist/` ZIP и файл `*.zip.sha256` с контрольной суммой.
Имя имеет вид `SorceryVoice-<версия>-<вариант>.zip`, версия берётся из
`[workspace.package]` в `Cargo.toml`.

| Команда | Вариант | Содержимое кроме документации |
|---|---|---|
| `./build.sh linux` или `./build.sh` | `linux-x64` | Клиент, сервер и графический менеджер |
| `.\build.ps1` или `./build.sh windows` | `windows-x64` | Три EXE |
| `./build.sh vps` | `vps-linux-x64` | Сервер и менеджер без GUI |
| `./build.sh server` | `server-linux-x64` | Только сервер |
| `./build.sh source` | `source` | Исходники, Cargo.lock, скрипты и CI |

В Linux выполните `(cd dist && sha256sum -c *.zip.sha256)`. В PowerShell
сравните результат `Get-FileHash .\dist\*.zip -Algorithm SHA256` с
`Get-Content .\dist\*.zip.sha256`. Архивы не содержат каталогов профилей.

## Проверки и CI

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked --no-default-features -p sorcery-server -p sorcery-server-manager
./scripts/smoke.sh linux dist/SorceryVoice-0.1.0-linux-x64.zip
./scripts/smoke.sh vps dist/SorceryVoice-0.1.0-vps-linux-x64.zip
./scripts/smoke.sh server dist/SorceryVoice-0.1.0-server-linux-x64.zip
```

Перед проверкой соберите нужные архивы. `smoke.sh` проверяет SHA-256,
распаковывает релиз во временную папку и создаёт профиль на loopback.
Для комплектов с менеджером проверяет Start, Status, экспорт, Stop, импорт
и повторный запуск; для настольного Linux также выполняет вход клиентом
с проверкой сертификата и сохранением закладки. Тесты не требуют микрофона.

[GitHub Actions](.github/workflows/ci.yml) запускается при push, pull request
и вручную. Задания собирают Linux, Windows MSVC и headless Linux,
проверяют зависимости серверной сборки и прикрепляют архивы с контрольными
суммами к запуску в **Actions → Artifacts**.

## Архитектура

Библиотеки `sorcery-proto`, `sorcery-transport`, `sorcery-ui` и `sorcery-audio` отделены
от трёх исполняемых программ. Менеджер запускает сервер отдельным процессом.
Управление и передача файлов используют раздельные потоки QUIC, голос —
QUIC DATAGRAM с Opus. Соединение защищено TLS 1.3, вход привязан к ключу
Ed25519 клиента. Сервер маршрутизирует голос и проверяет права доступа.
Форматы пакетов и IPC описаны в [PROTOCOL.md](PROTOCOL.md), обработка
звука, измерения и примеры — в [AUDIO.md](AUDIO.md).
