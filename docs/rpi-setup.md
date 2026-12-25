# Raspberry Pi: systém jen pro čtení + malý datový oddíl

Cíl: systém na SD kartě se za provozu nepřepisuje, takže ho nepoškodí ani vytažení ze
zásuvky a po restartu vždy nabootuje. Zapisuje se jen na malý datový oddíl, a to jen
při úpravě nastavení nebo když se tržbu nepodaří odeslat.

## Rozvržení

| Kde | Co | Režim |
|---|---|---|
| systémový oddíl | Raspberry Pi OS, program `/usr/local/bin/openeet`, spouštěcí skript, záložní kopie nastavení a certifikátu v `/etc/openeet/` | jen pro čtení (overlay) |
| oddíl `data`, složka `/data/openeet/` | `openeet.toml` (nastavení), `certifikat.p12`, `heslo`, `spool/` (neodeslané tržby) | zapisovatelný |

- Nastavení a certifikát změníte kdykoli bez vypínání ochrany (upravit soubor
  v `/data/openeet/`, pak `sudo openeet-rpi apply`). Příkaz nastavení zkontroluje, přepíše jím
  záložní kopii v `/etc/openeet/` a restartuje službu. Když je nastavení chybné, nic nezmění.
- Program je na chráněném oddílu. Při aktualizaci vypněte ochranu, spusťte `update` a ochranu
  znovu zapněte.
- Když je datový oddíl poškozený nebo chybí, spustí se program se záložní kopií nastavení
  z `/etc/openeet/`. Proto po každé změně spusťte `apply`; když se kopie liší, hlásí to `status`
  i log služby. Neodeslané tržby jsou pak jen v RAM (overlay chráněného systému) a při
  výpadku proudu by se ztratily. Prodej dál funguje, ale pokladna při každém placení ukáže
  varování „EET: chyba ulozeni dat na RPi“ a `status` hlásí WARNING. Opravte datový oddíl.

## Co openeet ukládá

- **Potvrzené tržby: nic natrvalo.** Každá tržba se před prvním odesláním zapíše jako jeden
  malý soubor JSON do `/data/openeet/spool/` a po přijetí POK se hned smaže. POK jde zpět do
  pokladny, Finanční správa má všechny tržby i s POK v DIS+ (MOJE daně).
- **Neodeslané tržby** v `spool/` zůstanou, dokud se je nepodaří odeslat (zákon: do 48 hodin).
  Přežijí i vypnutí nebo výpadek proudu během odesílání; po startu se hned pošlou znovu.
- **Když zápis nejde** (datový oddíl je jen pro čtení, plný nebo poškozený), prodej proběhne,
  neodeslané tržby drží openeet jen v paměti a pokladna při každém placení ukáže varování
  „EET: chyba ulozeni dat na RPi“, dokud se zápis znovu nepovede. openeet to
  zkouší každou minutu a pak tržby z paměti zapíše. Restart je potřeba jen tehdy, když oddíl
  chyběl už při startu služby.
- Zápis je atomický (dočasný soubor, `fsync`, přejmenování, `fsync` adresáře): po výpadku
  proudu je na disku buď stará, nebo nová verze, nikdy napůl zapsaný soubor.
- Tržby, které server odmítl (např. špatný certifikát), se přesunou do `spool/rejected/`
  a znovu se pošlou až po opravě: buď když je obsluha znovu zaplatí na pokladně, nebo příkazem
  `openeet requeue`. Ten vynechá účtenky, které pokladna nedokončila (při zastavené službě: spool
  smí používat jen jeden openeet naráz, `sale`, `retry` i `requeue` při běžící službě odmítnou).
- Soubor tržby, který nejde přečíst, se přesune do `spool/corrupt/` a pokladna ukazuje
  varování, dokud ho někdo neprověří a nesmaže.

## Instalace skriptem

Kartu připravíte ručně (krok 1). Program, nastavení a službu nainstaluje skript
[tools/rpi/openeet-rpi.sh](../tools/rpi/openeet-rpi.sh).

1. Připravte kartu s Raspberry Pi OS. V PC (např. GParted) zmenšete systémový oddíl a za
   něj vytvořte oddíl **ext4, 128–512 MB, s popiskem `data`**. Místo něj může být USB flash
   disk se stejným popiskem.
2. Na RPi nahrajte program `openeet` (sestavený pro ARM), `openeet.toml`, certifikát `.p12`
   a skript, a spusťte:

   ```
   sudo ./openeet-rpi.sh install ./openeet ./openeet.toml ./certifikat.p12
   ```

   Skript se zeptá na heslo k certifikátu, připojí oddíl `data` (do `/etc/fstab` s `nofail`,
   takže start na něm nikdy nezávisí), nakopíruje soubory, vytvoří záložní kopii nastavení,
   nainstaluje službu systemd, spustí ji a vypíše stav. Sám sebe zkopíruje do
   `/usr/local/bin/openeet-rpi`, takže další příkazy jdou spustit odkudkoli jako `sudo openeet-rpi …`.
3. Vyzkoušejte prodej z pokladny.
4. Zapněte ochranu a restartujte:

   ```
   sudo openeet-rpi ro-on && sudo reboot
   ```

Další příkazy:

| Příkaz | Co dělá |
|---|---|
| `sudo openeet-rpi status` | stav ochrany, datového oddílu, služby a neodeslané tržby |
| `sudo openeet-rpi apply` | použije změněné nastavení nebo certifikát z `/data/openeet/`, jde i se zapnutou ochranou |
| `sudo openeet-rpi debug on` | podrobný log služby včetně XML odeslaného do EET a odpovědi; platí i po restartu, jde i se zapnutou ochranou |
| `sudo openeet-rpi debug save` | uloží log služby do `/data/openeet/log/openeet-<datum>.log` (log v paměti začíná posledním startem RPi) |
| `sudo openeet-rpi debug off` | vrátí běžný log |
| `sudo openeet-rpi wifi off` | vypne wifi (RPi na kabelu); platí i po restartu, jde i se zapnutou ochranou. Bez jiného připojení odmítne, vynutí se `wifi off --force` |
| `sudo openeet-rpi wifi on` | zapne wifi; platí i po restartu |
| `sudo openeet-rpi ro-off && sudo reboot` | vypne ochranu (údržba, aktualizace systému) |
| `sudo ./openeet-rpi.sh update ./openeet` | ve složce nového balíčku: nahradí program i skript `openeet-rpi` (jen při vypnuté ochraně) |
| `sudo openeet-rpi ro-on && sudo reboot` | znovu zapne ochranu |

`install` i `update` také vypnou úsporu energie wifi (soubor
`/etc/NetworkManager/conf.d/99-openeet-wifi-powersave.conf`), protože se zapnutou úsporou
wifi na RPi vypadávala. `status` ukazuje její stav (`off` = vypnuto). Nejspolehlivější
je ale kabel (ethernet) a kvalitní napájecí zdroj. S kabelem wifi vypněte
(`sudo openeet-rpi wifi off`): nepoužitá wifi, která se nedokáže připojit, zaplňuje
systémový log. Stav uchovává služba `openeet-wifi.service`, která ho nastaví při každém startu.

Jak ochrana funguje: skript použije `overlayroot` stejně jako `raspi-config` (Performance
Options → Overlay File System), ale s volbou `recurse=0`. Bez ní by overlay zahrnul i oddíl
`/data`, zápisy by zůstaly jen v RAM a neodeslané tržby by se po restartu ztratily. Zároveň nastaví boot oddíl jen pro čtení.

## Kontrola

- `status` musí ukázat: ochrana zapnutá, datový oddíl připojen a zapisovatelný, služba `active`.
- Test výpadku: odpojte síť, udělejte prodej (pokladna dostane „QUEUED“), vytáhněte
  napájení, zapojte síť a napájení. Po startu se tržba sama doodešle a soubor zmizí.

Výpadek proudu přímo během odesílání: tržba už je v té chvíli zapsaná v `spool/`, po startu
se pošle znovu s příznakem „opakované odeslání“. Pokud ji EET mezitím přijalo, bere ji podle
specifikace jako tutéž tržbu.
