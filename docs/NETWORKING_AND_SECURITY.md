# Сетевой Стек, Безопасность и Хранение Данных

## 1. HTTPS / TLS 1.2 & 1.3 (`ferrum_platform::schannel`)

На платформе Windows x64 защищённые соединения `https://` устанавливаются напрямую через системный криптопровайдер **Windows SSPI / Schannel (`secur32.dll`)**:
- Жёсткое ограничение протоколов: разрешены исключительно **TLS 1.2** и **TLS 1.3** (`SCH_CREDENTIALS` v5), отключены устаревшие SSLv2/SSLv3/TLS 1.0/TLS 1.1 и слабые шифры (`RC4`, `< 128 bit`, `DH 480`).
- Автоматическая передача имени хоста через расширение **SNI (Server Name Indication)**.
- Строгая проверка цепочки сертификатов сервера через системное хранилище доверенных корневых сертификатов ОС (`SCH_CRED_AUTO_CRED_VALIDATION` + `SCH_USE_STRONG_CRYPTO`) и онлайн-проверка отзыва сертификатов (**OCSP / CRL** через `SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT`).
- Потоковое шифрование и расшифровка записей TLS (`EncryptMessage` / `DecryptMessage`) с защитой от переполнения буфера и корректной обработкой фрагментированных TCP-пакетов (`SEC_E_INCOMPLETE_MESSAGE`) и остаточных буферов (`SECBUFFER_EXTRA`).

## 2. HTTP/1.1, Кэширование (RFC 9111) и Куки (RFC 6265bis) (`ferrum_net`)

- **RFC 9111 HTTP Cache (`HttpCache`)**: двухуровневый кэш (RAM LRU до 32 МиБ / 512 записей + постоянный дисковый кэш `./browser_data/cache/`) с поддержкой `Cache-Control` (`max-age`, `no-cache`, `no-store`, `must-revalidate`, `immutable`), `Expires`, условной ревалидации `ETag` (`If-None-Match`) / `Last-Modified` (`If-Modified-Since`) → `304 Not Modified`, жёсткой перезагрузки (`Ctrl+Shift+R` / `Ctrl+F5`) и инспектора `about:cache`.
- **RFC 6265bis CookieJar (`CookieJar`)**:
  - Строгая изоляция `HttpOnly` между HTTP-транспортом и JS `document.cookie` (JS не видит и не может перезаписать/создать `HttpOnly`-куки).
  - Поддержка `Secure`, `HostOnly`, `Path`, `Max-Age` / `Expires` (с ограничением срока жизни 400 дней), префиксов `__Secure-` и `__Host-`.
  - Защита от суперкуки по списку Public Suffix (eTLD, включая `.com`, `.co.uk`, `.github.io` и др.) и кросс-доменной инъекции.
  - Защита от CSRF через `SameSite=Strict | Lax | None` (`Lax` по умолчанию; `SameSite=None` требует `Secure`) и заголовок `Sec-Fetch-Site`.
- **HSTS (`Strict-Transport-Security`)**: автоматическое принудительное повышение `http://` → `https://` (включая `includeSubDomains`) с сохранением в `./browser_data/hsts.tsv`.
- **Content-Security-Policy (`CSP`)**: парсер и контроль директив `default-src`, `script-src`, `style-src`, `img-src`, `connect-src`, блокировка `'unsafe-inline'` / `'unsafe-eval'` и `javascript:` URL при запрете политикой.
- **Сжатие и защита от DoS**:
  - Собственная реализация **RFC 1951 DEFLATE**, **RFC 1952 GZIP** и **RFC 1950 ZLIB** с жёстким лимитом распаковки **64 МиБ** (защита от zip-bomb).
  - Инкрементальное чтение `Content-Length` и `Transfer-Encoding: chunked` (без предварительной аллокации объявленного размера), отклонение конфликтующих дубликатов `Content-Length`, лимит заголовков и защита от **CRLF-инъекций** (HTTP Request/Response Splitting).
  - Защита редиректов (`301`/`302`/`303`/`307`/`308`): запрет перенаправления с `http/https` на привилегированные схемы (`file://`, `about:`, `javascript:`), очистка `Authorization`/`Cookie` при кросс-оригин редиректе.

## 3. Песочница JS, CORS и Изоляция локальных данных

- **Same-Origin Policy & CORS (`ferrum_js`)**: `fetch()` блокирует доступ веб-источников к `file://`/`about:`/`javascript:`, отбрасывает запрещённые заголовки (`Host`, `Cookie`, `Origin`, `Referer`, `Sec-*`), соблюдает CSP `connect-src` и проверяет `Access-Control-Allow-Origin` на кросс-оригин ответах.
- **Защита движков и GC**: Mark-and-Sweep сборщик мусора в `ferrum_js`, лимиты глубины вложенности парсеров HTML/JS/SVG/TTF, лимит стека вызовов и бюджета инструкций JS, проверки границ LEB128/секций Wasm и размеров текстур/шейдеров WebGL.
- **Песочница `file://` и безопасные загрузки**: строгая проверка канонического пути (`std::fs::canonicalize`) + декодирование `%2e%2e` и NUL-байтов запрещают выход за пределы каталога проекта. Загрузки `Content-Disposition: attachment` очищают имена файлов от path traversal (`../`, `\`, системных имён Windows `CON`/`NUL`/и т.д.) и сохраняются строго в `./browser_data/downloads/`.
- **Локальный профиль (`./browser_data/`)**:
  - `./browser_data/bookmarks.tsv` — закладки пользователя;
  - `./browser_data/history.tsv` — журнал посещённых страниц;
  - `./browser_data/downloads.tsv` и `./browser_data/downloads/` — история и файлы загрузок;
  - `./browser_data/settings.tsv` — настройки браузера;
  - `./browser_data/local_storage.tsv` — `window.localStorage`, изолированный по `origin`;
  - `./browser_data/cookies.tsv` — постоянные куки;
  - `./browser_data/hsts.tsv` — таблица HSTS;
  - `./browser_data/cache/` — дисковый HTTP-кэш.
