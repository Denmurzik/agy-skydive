<p align="center">
  <img src="assets/hero-banner.png" alt="Antigravity Skydive — Open-source альтернатива ChatGPT Skydive для Google Antigravity на Windows" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/Denmurzik/agy-skydive/releases/tag/v0.1.0"><img src="https://img.shields.io/badge/release-v0.1.0-3186FF?style=for-the-badge" alt="Release v0.1.0" /></a>
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011-0078D4?style=for-the-badge&logo=windows11&logoColor=white" alt="Windows 10/11" />
  <img src="https://img.shields.io/badge/Rust-Native%20Win32-FC413D?style=for-the-badge&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Google%20Antigravity-Plugin-00B95C?style=for-the-badge" alt="Google Antigravity Plugin" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-FFE432?style=for-the-badge" alt="MIT License" /></a>
</p>

<p align="center">
  <a href="README.md">🇬🇧 English</a> &nbsp;|&nbsp; <strong>🇷🇺 Русский</strong>
</p>

---

**Antigravity Skydive** — open-source **альтернатива ChatGPT Skydive**, написанная на нативном Rust специально для **Google Antigravity CLI (`/voice live`)** на Windows: **$0 за дополнительные API-ключи**, **0px увода курсора**, **офлайн RU/EN OCR**, **голосовые рефлексы `<15ms`** и **голосовое облачко Antigravity HUD на 60fps**.

Управляйте любыми приложениями Windows голосом в реальном времени, кликайте по тексту в Electron/canvas-окнах без единого скриншота, подсвечивайте элементы интерфейса сквозными подсказками и выполняйте мгновенные команды медиа и навигации — прямо внутри вашей сессии Google Antigravity.

---

## Живая демонстрация интерфейса

> Рендерится напрямую нативным Rust Win32/GDI-движком `agy-skydive-mcp.exe` (`WDA_EXCLUDEFROMCAPTURE`, `0% CPU` в простое).

| Голосовое облачко Antigravity и чистая капсула статуса | Скруглённый AI-курсор без захвата мыши и двойная волна клика |
| :---: | :---: |
| <img src="assets/cloud-demo.gif" alt="Голосовое облачко Antigravity с мягким градиентом и симметричной текстовой капсулой" width="420" /> | <img src="assets/cursor-demo.gif" alt="Скруглённый сине-голубой AI-курсор со шлейфом и двойной волной при клике" width="420" /> |
| 7-лепестковое объёмное облачко мягко реагирует на амплитуду голоса, а под ним аккуратно всплывает симметричная светлая капсула с текстом действия. | Скруглённый AI-курсор `18×20px` скользит по плавной дуге со шлейфом и пульсирует при клике, не уводя вашу физическую мышь (`0px` дрейфа). |

### Живой сценарий работы (Live Demo)

<p align="center">
  <img src="assets/demo-scenario.gif" alt="Живое демо на Windows: фокус окна, офлайн OCR-клик Create Note, ввод текста, сквозная подсказка на Send и клик с дрейфом мыши 0px" width="760" />
</p>

<p align="center">
  <a href="https://github.com/Denmurzik/agy-skydive/releases/download/v0.1.0/demo.mp4"><strong>Смотреть полное видео 1280×720 H.264 (demo.mp4)</strong></a> &nbsp;·&nbsp; Реальная запись Win32 с <code>SKYDIVE_ALLOW_CAPTURE=1</code>
</p>

> Запись без монтажа: пробуждение облачка HUD → офлайн OCR-клик **«Create Note»** → ввод текста → сквозная голубая стрелка и круг `guide` на **«Send»** → клик **«Send»** → зелёное подтверждение с дрейфом физической мыши **`0px`**.

---

## Почему Antigravity Skydive?

| Возможность | **Antigravity Skydive** | ChatGPT Skydive | Freefall (Windows) | Cua Driver |
| :--- | :---: | :---: | :---: | :---: |
| **Open-Source и вес бинарника** | **MIT · Нативный Rust (`~1 МБ`)** | Закрытый / macOS-first | Open-source | Open-source |
| **Дополнительные API-ключи / оплата** | **$0 (работает на вашей сессии `agy`)** | Подписка ChatGPT | Внешний LLM API | Внешний VLM API |
| **Нативный Windows 10/11 UIA + WinRT** | **Да (`0.7ms` горячий кэш UIA)** | Нет | Частично | Частично / через VM |
| **Офлайн OCR на устройстве (RU/EN)** | **`6.6–25.5ms` (`Windows.Media.Ocr`)** | Облачное зрение | Облачное зрение | Облачное зрение |
| **Без перехвата мыши (`GetCursorPos`)** | **`0px` дрейфа (`SendInput + PT_PEN`)** | Захватывает курсор | Двигает вашу мышь | Двигает курсор в VM |
| **Мгновенные локальные рефлексы** | **`<15ms` через Named Pipe** | Круг через облако | Круг через облако | Круг через облако |
| **Фоновое чтение UIA без фокуса** | **Да (без кражи фокуса)** | Только активное окно | Только активное окно | Только активное окно |
| **60fps HUD и сквозные подсказки** | **Да (`WDA_EXCLUDEFROMCAPTURE`)** | Оверлей macOS | Нет | Нет |
| **Непрерывный видеопоток экрана** | Только аудио (`/voice live`)* | Видеопоток | Скриншоты | Скриншоты |

> **\*Честный архитектурный компромисс:** режим `/voice live` в Google Antigravity передаёт полнодуплексный **аудиопоток**, а не непрерывное видео. Antigravity Skydive компенсирует это на уровне ОС:
> 1. **Горячий UIA-кэш (`0.7ms`)** + **`skydive_context.txt`** автоматически подставляют активное окно и кликабельные `#id`-элементы до начала первого хода модели — без лишнего вызова `see()`.
> 2. **Быстрые рефлексы (`<15ms`)** выполняют медиа, громкость, скролл, запуск приложений и безопасные клики напрямую через `\\.\pipe\agy-skydive-fast` без обращения к LLM-инструментам.
> 3. **Офлайн `Windows.Media.Ocr` (`6.6–25.5ms`)** находит и нажимает текст в «непрозрачных» приложениях (`Spotify`, `Ghostty`, Electron, Qt) без снятия и отправки скриншотов.
> 4. **Фоновый UIA** и **$0 дополнительных API-расходов** сохраняют высокую скорость и приватность внутри Antigravity.

---

## Замеренные бенчмарки на Windows 11

Все показатели сняты на реальной системе Windows 11 с релизными бинарниками:

| Подсистема / операция | Замер | Примечание |
| :--- | ---: | :--- |
| `see(mode="ui")` — горячий кэш UIA | **`0.7 ms`** | Кэшированное дерево активного окна с `#id`-ссылками |
| `find(query)` — UIA + OCR fallback | **`19 ms`** | Автоматический переход на офлайн OCR, если UIA вернул 0 совпадений |
| `Windows.Media.Ocr` (офлайн RU/EN) | **`6.6 – 25.5 ms`** | Локальный WinRT OCR; обеспечивает `click_text` без скриншотов |
| 3-зонная ROI-верификация | **`0.55 ms`** | Честные квитанции `[confirmed]`, `[no_effect]`, `[occluded]`, `[uipi_blocked]` |
| Пинг канала (`\\.\pipe\agy-skydive-fast`) | **`0.2 ms`** | `OwnerOnly` SID DACL, локальный одноэкземплярный канал |
| Быстрые голосовые рефлексы (end-to-end) | **`< 15 ms`** | `agy-skydive-hook.exe` (`<5ms`) → named pipe → ввод Win32 |
| Дрейф курсора (`GetCursorPos`) | **`0 px`** | Координаты мыши обновляются перед каждым атомарным `SendInput + PT_PEN` |
| Размер бинарника (`agy-skydive-mcp.exe`) | **`~1 МБ`** | Один нативный Rust-файл без внешних зависимостей (`opt-level="s"`, LTO) |
| Нагрузка HUD-оверлея в простое | **`0% CPU`** | Спящее Win32-окно; просыпается на 60fps только при действии или речи |

---

## Установка

### Установка одной командой PowerShell (рекомендуется)

Скачивает релизные бинарники (`agy-skydive-mcp.exe`, `agy-skydive-hook.exe` с проверкой `SHA256SUMS.txt`) и устанавливает плагин Antigravity и профиль агента `skydive` в `~/.gemini/config/`:

```powershell
irm https://raw.githubusercontent.com/Denmurzik/agy-skydive/main/install.ps1 | iex
```

### Сборка из исходников

Требуется [Rust](https://rustup.rs/) (`cargo`) на Windows 10/11 (x64):

```powershell
git clone https://github.com/Denmurzik/agy-skydive.git
cd agy-skydive
.\install.ps1 -FromSource
```

Либо ручная сборка:

```powershell
cargo build --release
.\install.ps1 -LocalBinDir .\target\release
```

---

## Быстрый старт

1. Запустите Google Antigravity CLI с установленным профилем агента `skydive`:

```powershell
agy --agent skydive --model gemini-helium-low --effort none
```

2. Нажмите **`F6`** (или введите `/voice live`), чтобы включить полнодуплексный голосовой режим.
3. Просто говорите — голосовое облачко Antigravity HUD появится автоматически во время работы, а ваша мышь останется полностью свободной.

---

## Примеры голосовых команд

| Что вы говорите | Что происходит под капотом | Задержка |
| :--- | :--- | :---: |
| *«Поставь на паузу»* / *«Pause the music»* | PreInvocation-хук вызывает `quick(play_pause)` через `\\.\pipe\agy-skydive-fast` → `[REFLEX_DONE]` | **`<15 ms`** |
| *«Сделай погромче»* / *«Выключи звук»* | Мгновенный медиа/громкостной рефлекс по named pipe без вызова инструментов LLM | **`<15 ms`** |
| *«Открой Spotify»* / *«Открой Telegram»* | Разрешённый рефлекс `launch_app` мгновенно запускает или фокусирует окно | **`<15 ms`** |
| *«Нажми Настройки»* | Использует `#id` из `[SKYDIVE_LIVE_CONTEXT]` в один ход `act` — без `see()` | **1 ход** |
| *«Нажми "Любимые треки" в Spotify»* | Запускает офлайн `Windows.Media.Ocr` через `act(click_text)` без скриншотов | **`~24 ms` OCR** |
| *«Покажи, где кнопка Экспорт»* | Рисует сквозную стрелку/круг/подпись через `guide`, ничего не нажимая | **Мгновенный HUD** |
| *«Нажми Отправить»* / *«Удали файл»* | **Заблокировано denylist-фильтром** мгновенных рефлексов — безопасно передаётся модели | **Под защитой** |

---

## Инструменты и возможности

`agy-skydive-mcp.exe` предоставляет **6 eager MCP-инструментов** для быстрого управления рабочим столом:

| Инструмент | Назначение | Возможности |
| :--- | :--- | :--- |
| **`see`** | Осмотр окон, дерева UIA (`#id`-ссылки) и опциональных JPEG-скриншотов с Set-of-Mark | Режимы: `ui` (`0.7ms` hot), `both`, `screen`, `windows`; автоматическая маскировка паролей |
| **`find`** | Поиск элементов по имени, `automation_id`, значению или роли | Сразу сохраняет кликабельные `#id`; авто-фоллбэк на офлайн RU/EN OCR |
| **`act`** | Пакетное выполнение GUI-шагов с замкнутой проверкой и `fallback` | `focus`, `open`, `launch_or_focus`, `click`, `click_text`, `hover`, `move`, `drag`, `mouse_down`/`up`, `type`, `key`, `key_down`/`up`, `scroll` (`bg`/пиксели), `wait_ui`, `wait_window`, `wait_idle`; квитанции `[confirmed]`, `[no_effect]`, `[occluded]`, `[uipi_blocked]`, `[stale_ref]` |
| **`guide`** | Сквозные визуальные подсказки поверх экрана без кликов | `arrow`, `circle`, `box`, `badge` с TTL и цветами; невидимы для захвата экрана |
| **`quick`** | Мгновенные рефлексы без смены фокуса (`<5ms`) | `play_pause`, `next_track`, `prev_track`, `vol_up`, `vol_down`, `mute`, `fullscreen`, `minimize`, `scroll_down`, `scroll_up`, `back` |
| **`clipboard`** | Чтение и запись Unicode-текста в буфер обмена Windows | `get` / `set` с полной поддержкой кириллицы и UTF-16 |

---

## Архитектура

<p align="center">
  <img src="assets/architecture.png" alt="Архитектурная схема Antigravity Skydive" width="100%" />
</p>

1. **Voice Live (`F6` / полный дуплекс):** Google Antigravity CLI передаёт живую речь и транскрипт в хук `PreInvocation`.
2. **PreInvocation Hook (`agy-skydive-hook.exe`, `<5ms`):** Активируется **строго** в живых голосовых ходах (парный тег `<talker_agent_context>` — **нулевое вмешательство в обычные текстовые и кодинг-чаты**).
   - **Ветка быстрых рефлексов (`<15ms`):** Безопасные команды медиа, громкости, скролла, разрешённых приложений и безопасных кликов уходят напрямую в `\\.\pipe\agy-skydive-fast` и возвращают `[REFLEX_DONE]`.
   - **Ветка Zero-Turn контекста (`~4ms`):** Читает `skydive_context.txt` и подставляет `[SKYDIVE_LIVE_CONTEXT]` (активное окно + горячие `#id`-элементы UIA и их координаты), чтобы модель действовала сразу в 1 ход без `see(mode="ui")`.
3. **Нативный Rust MCP-сервер (`agy-skydive-mcp.exe`, `~1 МБ`):** Объединяет `0.7ms` горячий кэш UIA, `6.6–25.5ms` офлайн WinRT OCR, `0.55ms` 3-зонную ROI-проверку, атомарный ввод `SendInput + PT_PEN` (`0px` дрейфа) и 60fps оверлей с голосовым облачком Antigravity и скруглённым AI-курсором.

---

## Безопасность и приватность

- **Аварийная остановка `Esc×2`:** Двойное нажатие `Esc` — единственный аппаратный стоп-кран: мгновенно прерывает любую серию `act`, вспыхивает коралловой индикацией на облачке и отпускает все зажатые модификаторы. Обычное движение мыши не вызывает ложных прерываний.
- **Деструктивный denylist (RU + EN):** Инфинитивы и повелительные формы опасных действий (`отправ`, `удал`, `закр`, `оплат`, `куп`, `перевод`, `подтверд`, `стере`, `очист`, `сброс`, `выключ`, `перезагруз`, `delete`, `send`, `close`, `pay`, `buy`, `transfer`, `confirm`, `submit`, `erase`, `wipe`, `shutdown`, `reboot` и др.) жёстко заблокированы для мгновенных рефлексов и всегда передаются модели.
- **Защищённый локальный канал (`OwnerOnly` DACL):** `\\.\pipe\agy-skydive-fast` использует Windows Security Descriptor только для SID текущего пользователя (`OwnerOnly`), `PIPE_REJECT_REMOTE_CLIENTS` и `FILE_FLAG_FIRST_PIPE_INSTANCE` (`nMaxInstances = 1`), а также строгий allowlist операций (без произвольного `act` по каналу).
- **Ноль вмешательства в кодинг-чаты:** `agy-skydive-hook.exe` полностью неактивен в обычных текстовых сессиях и возвращает пустой ответ, если в запросе нет парного голосового контекста.
- **Автоматическая маскировка паролей:** Поля паролей (`IsPassword`) автоматически скрываются в снимках UIA и в `skydive_context.txt`.
- **Невидимость HUD для записи (`WDA_EXCLUDEFROMCAPTURE`):** Облачко, капсула, AI-курсор и подсказки `guide` полностью исключены из скриншотов, OCR и демонстрации экрана.

---

## Удаление

Запустите скрипт удаления, чтобы корректно остановить `agy-skydive-mcp.exe` и удалить плагин вместе с профилем агента `skydive`:

```powershell
irm https://raw.githubusercontent.com/Denmurzik/agy-skydive/main/uninstall.ps1 | iex
```

Или локально из клонированного репозитория:

```powershell
.\uninstall.ps1
```

---

## Лицензия

Распространяется под лицензией [MIT](LICENSE).
