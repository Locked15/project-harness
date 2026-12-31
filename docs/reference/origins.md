# Происхождение кода

Репозиторий сохранил историю [Zdo RPG AI](https://github.com/drzdo/zdo-rpg-ai/tree/a8b6de22ee8aedd5830762acd2173f84758ece43) Дмитрия Зганяйко (Dmitrii Zganiaiko) и [общую ревизию Harness](https://github.com/Locked15/project-harness/tree/10247c8332378ad2a9198561ffe16c806da6bcef). Исходная реализация C# доступна в этой истории. Библиотека на Rust распространяется по GPL-3.0-only. Сохраняй сведения об авторах, датах изменений, [текст лицензии](../../LICENSE) и соответствующие исходники при распространении.

Игровые ресурсы, происхождение Lua и патч движка сопровождает [Harness OpenMW Connector](https://github.com/Locked15/harness-openmw-connector/tree/develop). Независимый расширитель [OMWSE](https://github.com/Locked15/omwse/tree/develop) имеет собственную историю и контракт. У ядра нет зависимости от этих двух проектов.

Прямые зависимости приведены в [Cargo.toml](../../Cargo.toml). SQLite собирается локально. Для аудиоввода опционально используется CPAL. Перед распространением проверь фактический состав через `cargo metadata --locked --format-version 1` и уведомления поставщиков.
