# openeet: uživatelská příručka

Příručka pro provozovatele a obsluhu pokladny **Quorion QMP 2000** připojené k EET 2.0
přes openeet na Raspberry Pi. Instalace je popsaná v [rpi-setup.md](rpi-setup.md),
testovací postup v [hw-test.md](hw-test.md).

## 1. Co openeet dělá

openeet je program na Raspberry Pi (dále RPi), který nahrazuje původní EET box
Quorion. Pokladna mu po každém zaplacení předá tržbu a openeet ji:

1. uloží na datový oddíl RPi (aby se neztratila),
2. podepíše pokladním certifikátem a odešle Finanční správě (EET 2.0),
3. vrátí pokladně výsledek: kód **POK**, který se vytiskne na účtenku v řádku FIK,
4. po přijetí POK tržbu z RPi smaže.

Obsluha na pokladně nic navíc nespouští ani nepotvrzuje.

```
Pokladna QMP 2000  ──USB──  Raspberry Pi (openeet)  ──internet──  EET 2.0 (Finanční správa)
```

## 2. Co potřebujete

- Pokladnu Quorion QMP 2000 s českým EET firmwarem (výpis 305 + TYPE ukazuje
  „Czech Log Activated“) a nastaveným **parametrem 203 = 19** (EET přes USB).
- Raspberry Pi 3, 4 nebo 5 se zdrojem, SD kartou a s openeet nainstalovaným podle
  [rpi-setup.md](rpi-setup.md). Doporučujeme mít připravenou **náhradní SD kartu**
  se stejnou instalací.
- USB kabel A–B (tiskárnový) mezi RPi a pokladnou.
- Internet pro RPi (kabel nebo Wi-Fi).
- Pro ostrý provoz: registraci v EET, evidenční jednotku (provozovnu) a **pokladní
  certifikát** (`.p12`) z DIS+ na portálu MOJE daně.

## 3. Zapnutí a každodenní provoz

1. Zapněte RPi (stačí ho nechat trvale zapnuté) a pokladnu. openeet se spustí sám
   asi do minuty po zapnutí RPi.
2. Na začátku dne doporučujeme **echo test**: na pokladně **6000 + TYPE**.
   Pokladna vytiskne výpis s verzí openeet, DIČ a číslem provozovny a na konci
   **Echo OK**. Echo test ověří spojení pokladny s RPi, certifikát i spojení se serverem EET.
3. Prodávejte jako obvykle. Po zaplacení pokladna počká na odpověď (obvykle zlomek
   sekundy, nejvýš několik sekund) a vytiskne účtenku.

Na účtence najdete:

| Řádek na účtence | Co obsahuje |
|---|---|
| FIK | kód POK z EET 2.0 (39 znaků). Při testech na Playgroundu končí `-ff` a neplatí. |
| BKP | samé nuly. EET 2.0 BKP nepoužívá, pokladna ale řádek vytiskne vždy. |
| DIČ | DIČ poplatníka z nastavení openeet |
| Provozovna: | číslo evidenční jednotky z DIS+ |
| DIC POV: | DIČ pověřujícího poplatníka, jen pokud je nastavené, jinak prázdné |
| Pokladna: | zůstává prázdné (text pochází z programování pokladny, box ho vyplnit neumí) |
| na konci (např. `L0001`, `136942`) | označení pokladny a pořadové číslo účtenky, které jde do EET |

Storno nebo vratka je na pokladně nová účtenka se zápornou částkou. Odešle se do EET
stejně jako prodej a dostane vlastní POK.

Čas tržby posílá openeet podle hodin RPi, které se samy seřizují z internetu. Dokud se
hodiny RPi po zapnutí neseřídí (RPi nemá baterii s hodinami), použije se čas z pokladny.
Hodiny pokladny pak na EET nemají vliv. Občas je srovnejte, ať na účtenkách sedí čas.

## 4. Hlášení na pokladně a co s nimi

### Účtenka bez FIK (offline)

Když RPi nemá internet nebo server EET neodpoví včas, **prodej proběhne normálně**,
jen na účtence chybí FIK. Tržba zůstane uložená v RPi a openeet ji sám znovu odesílá
(každou minutu), dokud ji EET nepřijme. Zákon na to dává 48 hodin.

Zkontrolujte internet (router, kabel, Wi-Fi). Neodeslané tržby pak openeet odešle sám.

### Varování „EET OFFLINE: … neodeslanych …“

Když nějaká tržba čeká na odeslání déle než hodinu, ukáže pokladna při každém placení
varování, například:

```
EET OFFLINE: 3 neodeslanych, nejstarsi 2 h. Zkontrolujte internet.
```

**Prodej přitom normálně proběhne**, na účtence je jen malá značka varování (kód 90) u DIČ.
Varování zmizí samo, jakmile se tržby odešlou. Pokud trvá dlouho a blíží se 48 hodin,
řešte připojení RPi k internetu přednostně. Hodinový limit se dá změnit v nastavení
(`offline_warning_minutes`).

### Varování „EET: chyba ulozeni dat na RPi (datovy oddil)“

RPi nemůže ukládat tržby na datový oddíl: oddíl se nepřipojil, je jen pro čtení, plný nebo
poškozený (vadná SD karta nebo USB flash). **Prodej normálně proběhne**, ale neodeslané tržby
má openeet jen v paměti a při výpadku proudu by se ztratily.

Varování se ukazuje při každém placení, dokud se oddíl neopraví. Když začne sám znovu fungovat,
openeet tržby z paměti do minuty zapíše a varování zmizí. Jinak:

1. Počkejte, až se neodeslané tržby odešlou. Restart nebo vypnutí RPi by je smazalo z paměti.
   Spusťte `sudo openeet-rpi log`. Dokud nějaká tržba čeká, přibývá v logu asi každou minutu
   řádek `resend: … still waiting`. Když dvě minuty žádný takový řádek nepřibude nebo poslední
   ukazuje `0 still waiting`, nic už nečeká. Příkaz `status` tržby v paměti neukáže.
   Když řádky přibývají dál, zkontrolujte internet.
2. Restartujte RPi.
3. Když varování nezmizí, vyměňte SD kartu za náhradní.

### Varování „EET: … poskozenych zaznamu trzeb na RPi“

RPi našlo soubor neodeslané tržby, který nejde přečíst (např. vadná SD karta). Soubor
přesunulo do `/data/openeet/spool/corrupt/`, aby se neztratil. Prodej normálně proběhne,
varování se ale ukazuje při každém placení, dokud je soubor ve složce `corrupt/`. Pošlete ho
(nebo log, kapitola 7) servisu a po vyřešení ho smažte.

### Varování z EET („EET varovani …“)

EET může tržbu přijmout a zároveň poslat varování, že je něco v nastavení špatně.
Pokladna ukáže text na displeji, **prodej proběhne** a účtenka má FIK; u DIČ je jen značka
s kódem varování. Chybu v nastavení opravte (kapitola 6), jinak se varování bude opakovat
u každé účtenky.

| Kód | Význam | Co opravit |
|---|---|---|
| 1 | DIČ ve zprávě neodpovídá certifikátu | `eic_popl` nebo certifikát |
| 2 | chybné DIČ pověřujícího poplatníka | `eic_poverujiciho` |
| 4 | čas tržby je v budoucnosti | hodiny RPi (musí mít internet) |
| 5 | čas tržby je příliš v minulosti | hodiny RPi; nebo šlo o pozdě doodeslanou tržbu |
| 6 | neplatné číslo provozovny | `id_jednotky` podle DIS+ |
| 7 | DIČ pověřujícího je stejné jako DIČ poplatníka | `eic_poverujiciho` smazat |

Úplný přehled všech odpovědí EET a toho, co s nimi pokladna udělá, je v [eet-odpovedi.md](eet-odpovedi.md).

### Chyba 997 (prodej zablokován)

Pokladna ukáže chybu s kódem **997** a text, a prodej **nedokončí**. Účet zůstává otevřený.

| Text na displeji | Příčina | Co dělat |
|---|---|---|
| `EET chyba <kód>: <popis>` | EET tržbu odmítl (kódy 0, 2, 3, 4, 6, 7), většinou kvůli nastavení: špatný nebo prošlý certifikát (4), neplatné DIČ (6). Dočasné chyby EET (kód −1, 8, porucha serveru) prodej neblokují, tržba jde jako offline. | Opravit nastavení nebo certifikát (viz kapitola 6). Až pak **CLEAR** a znovu zaplatit. |
| `Chybna data: …` | pokladna poslala tržbu, kterou nejde přečíst (chybí částka nebo číslo účtenky) | **CLEAR** a znovu zaplatit; když se opakuje, poslat log z RPi (kapitola 7). |

Po chybě stiskněte **CLEAR** a zaplacení zopakujte. Stejná účtenka se pak odešle znovu,
nevznikne nová tržba (platí i po restartu RPi).

### Pokladna hlásí chybu logu / boxu a nedovolí prodat

To znamená, že **RPi vůbec neodpovídá**: je vypnuté, openeet neběží nebo je odpojený
USB kabel. Pokladna si v tom případě tržbu nepamatuje a prodej zablokuje.

1. Zkontrolujte USB kabel na obou stranách a že RPi svítí.
2. Po vytažení a zastrčení USB kabelu se openeet do pár sekund připojí sám. Nejspolehlivější je
   mít v `openeet.toml` jako `register_device` stálý název z `ls -l /dev/serial/by-id/`
   (QMP 2000: `/dev/serial/by-id/usb-STMicroelectronics_STR91x_Virtual_COM_Port_Demo_1.000-if00`).
   S `/dev/ttyACM0` openeet zkusí i jiná čísla (`/dev/ttyACM1` …).
   Když se openeet nepřipojí, odpojte a zapojte napájení RPi a počkejte minutu.
3. Zkuste echo test 6000 + TYPE.
4. Když RPi nenaběhne, vložte náhradní SD kartu.

**Nouzový provoz bez RPi:** parametr 203 nastavte zpět na původní hodnotu (bez EET boxu).
Pokladna pak prodává, ale **tržby se do EET neevidují**. Používejte jen krátkodobě,
při výpadku evidence se řiďte zákonem a pokyny Finanční správy.

### Výsledek echo testu

| Výpis | Význam |
|---|---|
| Echo OK | funguje spojení s RPi, certifikát i spojení se serverem EET |
| Echo Error 999 „EET server nedostupny …“ | RPi se nedostane na server EET: internet |
| Echo Error 995 | prošlý certifikát (kapitola 6) |
| Echo Error 997 + text | EET ověřovací zprávu odmítl: nastavení nebo certifikát |
| Echo Error 1–7 + text | varování EET (tabulka výše): chyba v nastavení |

## 5. Provoz Raspberry Pi

- Systém na SD kartě je **jen pro čtení**, takže RPi můžete kdykoli vypnout vytažením
  ze zásuvky a po zapnutí vždy naběhne. Zapisuje se jen na malý datový oddíl
  `/data/openeet/`.
- Na RPi se **neukládá archiv tržeb**. Potvrzené tržby a jejich POK jsou v DIS+
  na MOJE daně. Vlastní evidenci tržeb (kvůli daňové kontrole) vedete jako dřív:
  účtenky, uzávěrky a žurnál pokladny.
- Stav zjistíte přes SSH ve složce, kam jste rozbalili balíček openeet:

  ```
  sudo openeet-rpi status
  ```

  Ukáže, zda je zapnutá ochrana systému, zda je datový oddíl zapisovatelný, zda služba
  běží (`active`), kolik tržeb čeká na odeslání a do kdy platí certifikát.
- Ruční doodeslání čekajících tržeb (běžně není potřeba, služba to dělá sama):

  ```
  sudo sh -c 'OPENEET_CERT_PASSWORD=$(cat /data/openeet/heslo) openeet -c /data/openeet/openeet.toml retry'
  ```
- Průběžný log služby: `sudo openeet-rpi log` (ukončení Ctrl+C).
- Podrobný log pro hledání chyb: `sudo openeet-rpi debug on` (včetně XML pro EET a odpovědi),
  uložení do souboru `sudo openeet-rpi debug save` (do `/data/openeet/log/`), vypnutí
  `sudo openeet-rpi debug off`. Log se drží v paměti, na kartu se zapíše jen při `debug save`.
- Je-li RPi připojené kabelem, wifi můžete vypnout: `sudo openeet-rpi wifi off`
  (zpět `sudo openeet-rpi wifi on`). Nastavení platí i po restartu.

## 6. Nastavení a certifikát

Nastavení je v souboru `/data/openeet/openeet.toml`. Úprava nevyžaduje vypnutí ochrany:
upravte soubor a spusťte `sudo openeet-rpi apply`. Příkaz nastavení zkontroluje, uloží ho i do
záložní kopie na systémovém oddílu a restartuje openeet. Bez `apply` by se při poruše datového
oddílu použilo staré nastavení, například testovací server.

| Položka | Význam |
|---|---|
| `eic_popl` | vaše DIČ, např. `CZ12345678`; musí odpovídat certifikátu |
| `id_jednotky` | číslo evidenční jednotky (provozovny) z DIS+; tiskne se jako „Provozovna:“ |
| `id_pokl` | označení pokladny (až 20 znaků) |
| `certificate` | soubor s pokladním certifikátem `.p12` |
| `environment` | **povinné**: `playground` = test (POK neplatí), `production` = ostrý provoz |
| `offline_warning_minutes` | po kolika minutách čekání ukázat varování offline (0 = nikdy) |
| `eic_poverujiciho` | DIČ pověřujícího poplatníka, jen pokud evidujete za někoho jiného |

**Platnost certifikátu je 366 dní.** Datum konce ukáže `sudo openeet-rpi status`. Včas si v DIS+
vygenerujte nový certifikát a nahrajte ho:

1. Nový `.p12` zkopírujte do `/data/openeet/` (např. jako `certifikat.p12`, přepsáním starého).
2. Heslo k certifikátu uložte do `/data/openeet/heslo`.
3. `sudo openeet-rpi apply` a echo test na pokladně (musí dát Echo OK).

Účtenky, které pokladna kvůli chybě 997 nedokončila, zaplaťte po opravě znovu na pokladně.
Do EET jdou s původním časem, takže vznikne jen jedna tržba, i když jste mezitím restartovali RPi.

Příkaz `requeue` potřebujete jen pro tržby, jejichž účtenka se vytiskla bez FIK a EET je odmítl
až při pozdějším odeslání. Nedokončené účtenky vynechá a vypíše. Když chcete některou přesto
odeslat, napište za `requeue` její číslo (služba musí na chvíli stát, jinak `requeue` odmítne pracovat, aby se tržba neposlala dvakrát):

```
sudo systemctl stop openeet
sudo sh -c 'OPENEET_CERT_PASSWORD=$(cat /data/openeet/heslo) openeet -c /data/openeet/openeet.toml requeue'
sudo systemctl start openeet
```

### Co openeet posílá do EET (v logu)

Každé odeslání tržby zapíše do logu služby jeden řádek s režimem a vyplněnými údaji
(bez celé podepsané XML zprávy), například:

```
EET send [resend, attempt 2] prvni_zaslani=false overeni=false uuid_zpravy=… dat_odesl=2026-12-15T18:01:05+01:00 | eic_popl=CZ00000019 id_jednotky=11 id_pokl=L0001 porad_cis=137062 dat_trzby=2026-12-15T18:00:00+01:00 celk_trzba=137.00
```

- režim `first send` = první odeslání (`prvni_zaslani=true`), `resend` = opakované
  odeslání neodeslané nebo odmítnuté tržby, `check` = ověřovací režim (`openeet check`,
  nic se neeviduje), číslo `attempt` = kolikátý pokus o tuto tržbu,
- nepovinné údaje (`eic_poverujiciho`, `povereni_vice_popl`, `urceno_cerp_zuct`, `cerp_zuct`)
  se vypíšou jen když jsou vyplněné,
- po potvrzení následuje řádek `sale … confirmed, POK …`, při chybě varování nebo chyba.

Zobrazit je jde např. `sudo journalctl -u openeet --since today | grep "EET send"`.
Celou XML zprávu ukáže `openeet-rpi debug on`.

## 7. Když potřebujete pomoc

Pošlete:

- výstup `sudo openeet-rpi status`,
- log služby (`sudo journalctl -u openeet --since today > openeet.log`),
- fotku displeje pokladny a účtenky.

Na pokladně **nikdy** nedělejte BootBlock, nahrávání firmwaru ani tovární reset:
přišli byste o českou EET verzi firmwaru a o aktivaci EET.

## 8. Časté otázky

**Musím po zapnutí RPi něco spouštět?** Ne, openeet je služba a spustí se sám.

**Co když vypadne proud během odesílání?** Tržba je v tu chvíli už uložená. Po zapnutí
RPi se pošle znovu jako opakované odeslání.

**Vytiskne se FIK na účtenku, když EET neodpoví?** Ne. Účtenka je bez FIK, tržba se
doodešle později a POK je pak v DIS+. Účtenka se znovu netiskne.

**Kde vidím všechny evidované tržby?** V DIS+ na portálu MOJE daně.

**Funguje to i s jinou pokladnou?** openeet umí i jednoduchý textový protokol pro jiné
pokladny (viz [README](../README.md)), ale tato příručka platí pro Quorion QMP 2000.
