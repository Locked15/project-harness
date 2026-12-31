# Harness Core

Библиотека Rust для социальных взаимодействий в RPG. Управляет доступом к инструментам, памятью, наблюдениями, убеждениями, ролями моделей и обработкой речи. Коннектор отвечает за игровые правила, интерфейс, локализацию и проверку результата в движке.

Собери библиотеку через `cargo build --locked` и проверь внешний контракт командой `cargo test --locked --test contract`. Нужны стабильный Rust и компилятор C для встроенной SQLite. Игра и ключи для тестов не требуются.

[Документация Harness](docs/README.md) · [Коннектор OpenMW](https://github.com/Locked15/harness-openmw-connector/tree/develop) · [OMWSE](https://github.com/Locked15/omwse/tree/develop) · [GPL-3.0-only](LICENSE)
