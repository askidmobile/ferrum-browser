# Сторонние уведомления и лицензии встроенных таблиц данных

**Ferrum Browser** собран с **нулевым числом внешних Rust-крейтов** (`Zero External Crates`): в `Cargo.toml` и `Cargo.lock` присутствуют исключительно 12 внутренних крейтов рабочего пространства (`ferrum-browser`, `ferrum_platform`, `ferrum_media`, `ferrum_net`, `ferrum_image`, `ferrum_html`, `ferrum_css`, `ferrum_render`, `ferrum_wasm`, `ferrum_webgl`, `ferrum_layout`, `ferrum_js`).

Для соблюдения веб-стандартов в репозиторий включены компактные сгенерированные или спецификационные таблицы данных, распространяемые под открытыми лицензиями:

1. **WHATWG Encoding Standard (`encodings.json`, `indexes.json` -> `crates/ferrum_net/src/charset/data/*.bin`)**
   - Назначение: полная поддержка всех 39 веб-кодировок (`Shift_JIS`, `EUC-JP`, `ISO-2022-JP`, `GBK`, `gb18030`, `Big5`, `EUC-KR`, 27 однобайтовых кодировок и др.).
   - Лицензия: **CC0 1.0 Universal** (см. `crates/ferrum_net/src/charset/data/LICENSE.txt`).
   - Воспроизводимая генерация: `tools/encoding_tables.py` с проверкой SHA-256 исходных файлов стандарта.

2. **Unicode Character Database & Unicode CLDR (`crates/ferrum_js/src/intl/`, `crates/ferrum_net/src/unicode/`)**
   - Назначение: таблицы нормализации, регистров, свойств символов Unicode, `Intl.*` локализаций и IDNA.
   - Лицензия: **Unicode-3.0 License** (<https://www.unicode.org/license.txt>).

3. **IANA Time Zone Database (TZDB) (`crates/ferrum_platform/src/time_zone.rs`, `crates/ferrum_js/src/temporal/`)**
   - Назначение: правила часовых поясов для `Date`, `Intl.DateTimeFormat` и `Temporal`.
   - Лицензия: **Public Domain** (<https://www.iana.org/time-zones>).

4. **Mozilla Public Suffix List (`crates/ferrum_net/src/public_suffix_list.dat`)**
   - Назначение: защита `CookieJar` от supercookie и проверка границ сайтов/разделов хранения.
   - Лицензия: **Mozilla Public License 2.0 (MPL-2.0)** (<https://publicsuffix.org/>).

5. **RFC 7932 Brotli Static Dictionary (`crates/ferrum_net/src/brotli/`)**
   - Назначение: встроенный статический словарь алгоритма сжатия Brotli (приложение A RFC 7932).
   - Лицензия: **MIT License** (спецификация Brotli / Google Inc., RFC 7932).
