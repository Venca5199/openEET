# Jak přispět / Contributing

Příspěvky jsou vítané: opravy chyb, ovladače dalších pokladen, zlepšení dokumentace.

1. U větší změny nejdřív založte issue, ať se domluvíme na postupu.
2. Před odesláním pull requestu spusťte:
   ```
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```
3. Každá změna chování potřebuje test. Pokud se týká odpovědí EET, doplňte i tabulku
   v [docs/eet-odpovedi.md](docs/eet-odpovedi.md).
4. Do repozitáře nikdy nedávejte skutečné certifikáty, hesla, DIČ ani logy z ostrého
   provozu. Pro testy slouží veřejný certifikát Playgroundu v `tests/fixtures/`.

Odesláním příspěvku souhlasíte, že bude zveřejněn pod licencí MIT (soubor [LICENSE](LICENSE)).

---

Contributions are welcome (bug fixes, drivers for other registers, docs). Open an issue
before larger changes, run `cargo clippy --all-targets -- -D warnings`
and `cargo test` before a pull request, add a test for every behaviour change, and never
commit real certificates, passwords, tax IDs or production logs. Contributions are
licensed under the MIT licence.
