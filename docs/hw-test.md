# Test na Raspberry Pi a pokladně Quorion QMP 2000

Cíl: ověřit celý řetězec pokladna → RPi (openeet) → EET 2.0 Playground → zpět na účtenku.
Když projdou všechny body v kapitole 5, je projekt připravený k dodání.

Zásady pro pokladnu: **nikdy** BootBlock, nahrávání firmwaru ani tovární reset (přišli
byste o českou EET verzi firmwaru a aktivaci). Před testem si zapište původní hodnoty
parametrů, ať je umíte vrátit. Během testu nedělejte Z uzávěrku.

## 1. Co budete potřebovat

- Raspberry Pi 3, 4 nebo 5, zdroj, SD kartu (8 GB stačí), síťový kabel nebo Wi-Fi.
- USB kabel A–B (tiskárnový) mezi RPi a pokladnou. Záloha: RS232 podle
  `research/notes/quorion_rs232_to_rpi_wiring.md` (MAX3232 na GPIO).
- Balíček `openeet-<verze>-aarch64.tar.gz` (64bitový Raspberry Pi OS) nebo `-armhf`
  (32bitový). Na GitHubu: Actions → „Raspberry Pi build“ → poslední běh → Artifacts,
  nebo Releases, až bude vydaná verze.
- Na test stačí veřejný Playground certifikát, je v balíčku (`tests/fixtures/`) a
  `openeet.example.toml` ho už používá.

## 2. Příprava RPi

1. Raspberry Pi Imager → Raspberry Pi OS Lite (64-bit), v nastavení zapnout SSH a Wi-Fi.
2. Datový oddíl `data` podle [rpi-setup.md](rpi-setup.md) (stačí až pro krok 6).
3. Nahrát a rozbalit balíček:
   ```
   scp openeet-*-aarch64.tar.gz pi@<ip-rpi>:
   ssh pi@<ip-rpi>
   tar xzf openeet-*-aarch64.tar.gz && cd openeet-*-aarch64
   cp openeet.example.toml openeet.toml
   ```

## 3. Test RPi bez pokladny (5 minut)

| # | Příkaz | Očekávaný výsledek |
|---|---|---|
| A1 | `./openeet --version` | `openeet 0.1.0` (program jde na RPi spustit) |
| A2 | `./openeet -c openeet.toml check` | `VERIFIED` (certifikát, podpis i spojení na EET fungují) |
| A3 | `./openeet -c openeet.toml sale 1 10.00` | `CONFIRMED POK …-ff (Playground, not valid)` |
| A4 | simulátor pokladny, viz níže | `Echo OK` a `receipt: FIK: …-ff` |

A4 vyzkouší ovladač Quorion na RPi bez pokladny. Terminál 1:
```
python3 qmp_register_sim.py --pty        # vypíše register_device = "/dev/pts/N"
```
Terminál 2 (do `openeet.toml` dejte `register_link = "quorion"` a vypsané `register_device`):
```
RUST_LOG=debug ./openeet -c openeet.toml run
```
Pak v terminálu 1 Enter. Simulátor pošle stav (6009), echo a prodej se dvěma sazbami DPH.

## 4. Propojení s pokladnou

1. Zapište si hodnoty parametrů **1, 2, 202, 203** (soubor 1) a **523, 525** (soubor 2).
2. Nastavte **203 = 19** (EET přes USB). Pokud pokladna hlásí kolizi s parametrem 1
   (USB pro QProg), dejte dočasně **1 = 0**.
3. Propojte USB kabelem a na RPi zkontrolujte:
   ```
   dmesg | tail -20          # má se objevit cdc_acm ... ttyACM0
   ls -l /dev/ttyACM*
   ```
   Když se nic neobjeví: pošlete výstup `lsusb` a `dmesg`; záloha je RS232
   (203 = číslo portu, v `openeet.toml` `register_device = "/dev/ttyUSB0"` nebo `/dev/serial0`).
4. V `openeet.toml`: `register_link = "quorion"` a `register_device` = stálý název z
   `ls -l /dev/serial/by-id/` (QMP 2000: `/dev/serial/by-id/usb-STMicroelectronics_STR91x_Virtual_COM_Port_Demo_1.000-if00`;
   nezmění se ani po vytažení a zastrčení kabelu). Jde i `/dev/ttyACM0`. Spusťte:
   ```
   RUST_LOG=debug ./openeet -c openeet.toml run 2>&1 | tee test-pokladna.log
   ```

## 5. Testy s pokladnou (Playground)

| # | Na pokladně | Očekávaný výsledek | Výsledek |
|---|---|---|---|
| T1 | 6009 + TYPE (stav EET) | pokladna nehlásí chybu, v logu `status poll answered` | |
| T2 | 6000 + TYPE (echo) | výpis „Release: openeet 0.1.0“, CZ00000019, 11, **Echo OK** | |
| T3 | prodej, 2 položky v různých sazbách DPH (např. 121 Kč a 15 Kč) | účtenka s **FIK = POK** (končí `-ff`), v logu `150=` = celková částka, `155=` = číslo účtenky, `120=` = čas prodeje | |
| T4 | storno / vratka | v logu záporná částka, účtenka s POK | |
| T5 | odpojit síť od RPi, prodej | pokladna prodej dokončí (účtenka bez FIK), na RPi v `spool/` jeden soubor; po připojení sítě do 1 minuty `resend: 1 confirmed` a soubor zmizí | |

Po testu pošlete: `test-pokladna.log`, fotky účtenek z T2–T5 a vyplněný sloupec Výsledek.

Ověřeno 10. 12. 2026: když RPi neodpovídá vůbec, pokladna ohlásí chybu logu a prodej
zablokuje (tržbu si sama nepamatuje). Stav 0 bez FIK prodej dokončí, nenulový stav ho zablokuje.

Co hlavně sledovat:
- jestli pokladna POK v poli FIK přijme a vytiskne celý,
- co vytiskne u řádku BKP (posíláme samé nuly),
- jak se zachová při offline odpovědi (T5): dokončí prodej, nebo hlásí chybu,
- jestli částka a číslo účtenky v logu odpovídají účtence.
Když se něco liší, upraví se odpověď v `src/quorion.rs` (funkce `reply_for`).

## 6. Instalace jako služba a test výpadku

```
sudo ./openeet-rpi.sh install ./openeet ./openeet.toml tests/fixtures/playground-CZ00000019.p12   # heslo aaaa1111
sudo openeet-rpi status          # služba active, datový oddíl zapisovatelný
sudo openeet-rpi ro-on && sudo reboot
```

| # | Test | Očekávaný výsledek | Výsledek |
|---|---|---|---|
| S1 | po restartu `sudo openeet-rpi status` | ochrana zapnutá, data zapisovatelná, služba active | |
| S2 | echo na pokladně | Echo OK bez zásahu na RPi | |
| S3 | odpojit síť, prodej, vytáhnout napájení RPi, vše zapojit | po startu se tržba sama doodešle, `spool/` prázdný | |
| S4 | vytáhnout a zapojit USB kabel pokladny, prodej | služba se do pár sekund sama připojí (v logu `register: Quorion on /dev/ttyACM0`, případně jiné číslo ttyACM), účtenka s POK | |
| S5 | 10× vytáhnout napájení za provozu | RPi vždy nabootuje, echo OK | |

Log služby: `sudo openeet-rpi log`.

## 7. Ostrý provoz

1. V DIS+ (MOJE daně): evidenční jednotka a pokladní certifikát (.p12).
2. `sudo openeet-rpi ro-off && sudo reboot`. V `openeet.toml` nastavit `eic_popl`,
   `id_jednotky`, `environment = "production"` a znovu spustit
   `sudo ./openeet-rpi.sh install ./openeet ./openeet.toml ./certifikat.p12`
   (přepíše nastavení i záložní kopii, zeptá se na heslo k certifikátu).
3. Echo na pokladně (ověřovací zpráva na ostrý server) musí dát Echo OK.
4. `sudo openeet-rpi ro-on && sudo reboot`.
5. Po prvním ostrém prodeji zkontrolovat tržbu v DIS+.
