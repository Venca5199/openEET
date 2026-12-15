# openeet

[![CI](https://github.com/Venca5199/openEET/actions/workflows/ci.yml/badge.svg)](https://github.com/Venca5199/openEET/actions/workflows/ci.yml)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)

openeet propojuje registrační pokladnu s **EET 2.0**, evidencí tržeb podle zákona
č. 180/2026 Sb. (rozhraní verze 4.1). Je napsaný v Rustu a běží na Raspberry Pi
připojeném k pokladně.

Pokladna předá tržbu, openeet ji podepíše pokladním certifikátem poplatníka a odešle
Finanční správě. Pokladně pak vrátí výsledek: potvrzovací kód **POK**, který se vytiskne
na účtenku, nebo zprávu, že se tržba odešle později, nebo chybu. Pokladna se tak vždy
dozví, jak odeslání dopadlo.

Dokumentace:

- [Uživatelská příručka](docs/uzivatelska-prirucka.md): každodenní provoz, hlášení na
  displeji a co dělat při potížích
- [Instalace na Raspberry Pi](docs/rpi-setup.md) se systémem jen pro čtení
- [Test s pokladnou](docs/hw-test.md) krok za krokem
- [English README](docs/README.en.md) pro vývojáře

## Proč openeet vznikl: Quorion QMP 2000

Pokladny **Quorion QMP 2000** jsou technicky v pořádku a jejich česká verze firmwaru
umí komunikovat s EET boxem. Výrobce je ale pro EET 2.0 znovu zprovoznit nechtěl, a tak
by skončily jako odpad. openeet proto převezme roli původního EET boxu Quorion: pokladna
mluví se „svým boxem“ jako dřív a openeet místo něj komunikuje s EET 2.0.

Jak to funguje:

- Pokladna se k Raspberry Pi připojí **USB kabelem A–B** (parametr pokladny 203 = 19),
  případně přes **RS232** (203 = číslo portu).
- Pokladna s boxem komunikuje protokolem s rámci DLE/STX, kontrolním součtem CRC-16/MODBUS
  a textovými řádky `NNN=hodnota`, ověřeným na skutečné pokladně. Popis najdete v
  [docs/quorion-protocol/eet-box-api.md](docs/quorion-protocol/eet-box-api.md).
- Z pokladny openeet přebírá celkovou částku (pole 150) a číslo účtenky (155).
  Čas tržby bere z hodin Raspberry Pi, protože hodiny pokladny bývají posunuté.
- POK vrací v poli FIK (002), které má stejný tvar, a pokladna ho vytiskne na účtenku.
- Na pokladně se mění jen jeden parametr, firmware ani program zůstávají. **Nikdy**
  nespouštějte BootBlock, nahrávání firmwaru ani tovární reset: přišli byste o českou
  verzi firmwaru s EET a její aktivaci.

## Stav projektu (15. 12. 2026)

openeet běží na Raspberry Pi se skutečnou pokladnou QMP 2000 a odesílá tržby na
testovací server EET 2.0 (Playground).

Hotovo a ověřeno:

- [x] Klient EET 2.0: podpis, odeslání a opakované odeslání do 48 hodin, ověřeno na Playgroundu
- [x] Ovladač pro Quorion QMP 2000
- [x] Test pokladny s emulátorem boxu (10. 12.): spojení přes USB, echo, prodej se dvěma
      sazbami DPH, storno, offline účtenka, blokující chyba 997, varování na displeji
      (pole 101), tisk FIK, DIČ a čísla provozovny na účtenku
- [x] Test pokladny se skutečným openeet proti Playgroundu (12. 12.): echo, prodej, storno
- [x] Samo se znovu připojí po odpojení a připojení USB kabelu (s cestou `/dev/serial/by-id/…`)
- [x] Celodenní provoz jako služba na RPi včetně výpadku Wi-Fi: tržby počkaly ve frontě,
      pokladna ukázala varování a po obnovení spojení se všechny odeslaly
- [x] Balíčky pro Raspberry Pi (aarch64, armhf) z GitHub Actions a instalační skript
      se systémem jen pro čtení

Zbývá:

- [ ] Ověřit na RPi opravy z 15. 12. (první odeslání po delší nečinnosti, vypnutá úspora
      energie Wi-Fi, ladicí log)
- [ ] Test výpadku proudu ([docs/hw-test.md](docs/hw-test.md), kapitola 6)
- [ ] Ověření ostrého certifikátu: ostrý server zatím nepřijímá spojení, zkusit znovu v lednu 2027
- [ ] Vydání verze (`git tag v1.0.0 && git push --tags`), balíčky se pak objeví v Releases
- [ ] První ostrá tržba a její kontrola v DIS+ (kapitola 7)

## Co EET 2.0 vyžaduje

Shrnutí oficiální specifikace je v
[docs/eet2-spec/EET2_API_requirements.md](docs/eet2-spec/EET2_API_requirements.md),
spolu s oficiálním XSD, WSDL a ukázkovým požadavkem. Stručně:

- Software ani hardware se necertifikuje. Poplatník v DIS+ (MOJE daně) zaregistruje
  evidenční jednotku (provozovnu) a vygeneruje si pokladní certifikát (`.p12`).
- Každá tržba je jedna podepsaná zpráva SOAP. Z pokladny pochází jen číslo účtenky,
  čas a celková částka (u storna záporná). Ostatní údaje jsou v nastavení.
- Server odpoví POK nebo chybou. Když odpověď nepřijde včas (limit aspoň 2 s), tržba se
  odešle znovu s příznakem „opakované odeslání“, nejpozději do 48 hodin.

## Ukládání dat

openeet ukládá co nejméně, aby šetřil SD kartu Raspberry Pi se systémem jen pro čtení:

- Před odesláním zapíše každou tržbu jako malý soubor do `spool_dir`
  (na RPi `/data/openeet/spool/`). Po přijetí POK ho hned smaže.
- Neodeslané tržby tam zůstanou a odešlou se samy, i po výpadku proudu.
- Potvrzené tržby ani POK se natrvalo neukládají, Finanční správa je má v DIS+.
- Když zápis selže, prodej pokračuje, tržba zůstane jen v paměti a pokladna ukáže varování.

## Sestavení a vyzkoušení na PC

```sh
cargo build --release
cp openeet.example.toml openeet.toml        # veřejný testovací certifikát Playgroundu
./target/release/openeet check              # ověří nastavení a certifikát (nic se neeviduje)
./target/release/openeet sale 1 123.40      # testovací tržba na Playground
./target/release/openeet status
```

Soubory `.p12` od CA EET používají šifru RC2, kterou OpenSSL 3 načte jen s providerem
„legacy“. Na Debianu a Raspberry Pi OS je součástí běžného balíčku `openssl`.

Příkazy: `run`, `sale`, `check`, `retry`, `requeue`, `status`, `sign` (viz `openeet --help`).

Hotové balíčky pro Raspberry Pi: GitHub → Actions → „Raspberry Pi build“ → poslední běh
→ Artifacts (`openeet-aarch64` pro 64bitový, `openeet-armhf` pro 32bitový Raspberry Pi OS).

## Jiné pokladny

Vše, co se týká pokladny, je za rozhraním `RegisterLink` v [src/register.rs](src/register.rs).
S nastavením `register_link = "line"` používá `openeet run` jednoduchý textový protokol
na stdin/stdout, vhodný pro testy a napojení jiných pokladen:

```
pokladna → SALE|<číslo účtenky>|<RRRR-MM-DD HH:MM:SS>|<částka>[|<id pokladny>[|<dobití>[|<čerpání>]]]
openeet  → OK|<číslo účtenky>|<POK>[|TEST]
           QUEUED|<číslo účtenky>|<důvod>
           ERR|<číslo účtenky>|<kód>|<text>
           INVALID|<číslo účtenky>|<text>
```

## Testy

`cargo test` spustí:

- jednotkové testy a kontrolu podpisu s oficiálním testovacím certifikátem Playgroundu,
- testy služby proti skriptovanému serveru a skutečné HTTP spojení na testovací server
  (`tests/http.rs`),
- testy nastavení `openeet.toml`, certifikátu a příkazů programu, včetně `openeet run`
  s pokladnou na pseudoterminálu (`tests/cli.rs`).

Tabulka v [docs/eet-odpovedi.md](docs/eet-odpovedi.md) uvádí všechny odpovědi, které může
EET 2.0 vrátit (kódy chyb a varování, chyby SOAP, žádná nebo poškozená odpověď), co
v každém případě dostane pokladna a který test to ověřuje (`tests/register_flow.rs`).

CI ukazuje v souhrnu každého běhu pokrytí řádků testy (`cargo llvm-cov`, v prosinci 2026
90 %). `tools/check_c14n.py` ověřuje kanonizaci XML a platnost proti XSD.
Pro testy bez hardwaru slouží simulátor pokladny
[tools/qmp_register_sim.py](tools/qmp_register_sim.py) (`--pty`).

## Licence a upozornění

openeet je pod licencí [MIT](LICENSE). Soubory v [docs/eet2-spec/](docs/eet2-spec/)
(WSDL, XSD, ukázková zpráva) pocházejí z oficiální dokumentace Finanční správy a licence
MIT se na ně nevztahuje.

Projekt není spojený s Finanční správou ČR ani s firmou Quorion; názvy výrobků patří jejich
vlastníkům. Software se poskytuje tak, jak je, bez záruky. Za správnou evidenci tržeb
odpovídá poplatník: ověřte si provoz v testovacím prostředí a v DIS+.

Chcete přispět? Viz [CONTRIBUTING.md](CONTRIBUTING.md). Bezpečnostní chyby hlaste podle
[SECURITY.md](SECURITY.md).
