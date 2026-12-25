# Odpovědi EET 2.0 a co s nimi openeet udělá

Podle specifikace rozhraní EET 2.0 v4.1 ([eet2-spec/](eet2-spec/), XSD: `Odpoved` = `Potvrzeni` nebo `Chyba`
+ 0–10 × `Varovani`; kód chyby −999…999, kód varování 1…999) a podle chování pokladny Quorion QMP 2000
ověřeného 10. 12. 2026.

Co pokladna dělá s odpovědí:
- **001=0 a FIK (002)**: prodej proběhne, na účtence je FIK (u EET 2.0 v něm je POK).
- **001=0 bez FIK**: prodej proběhne jako offline. Tržbu do 48 h pošle openeet sám, pokladna ji znovu neposílá.
- **101≠0 + text 110–118**: varování na displeji, prodej proběhne, u DIČ na účtence je značka.
- **001≠0 (997) + text 010–018**: chyba na displeji, **prodej neprojde**. Po CLEAR se dá zaplatit znovu.

Testy nepotřebují síť. Předají openeet připravenou odpověď EET a zkontrolují řádky pro pokladnu.
Soubor `tests/register_flow.rs` (RF), případně `src/response.rs` (R), `tests/service.rs` (S),
`tests/http.rs` (H, skutečné HTTP spojení na zkušební server v testu) a `tests/certificate.rs` (C).

## Prodej

| Odpověď EET | Význam podle specifikace | openeet | Pokladna dostane | Test |
|---|---|---|---|---|
| `Potvrzeni pok` | tržba evidována | nic neukládá, soubor ve `spool/` smaže | `001=0`, `002=POK`, `004=provozovna` | RF `confirmed_without_warning` |
| `Potvrzeni` + `Varovani 1` | DIČ ve zprávě ≠ DIČ v certifikátu | evidováno, varování do logu | jako výše + `101=1`, text „EET varovani 1: …“ | RF `warning_dic_not_matching_certificate`, `every_warning_code_reaches_the_register` |
| `Varovani 2` | chybné DIČ pověřujícího | totéž | `101=2` + text | RF `every_warning_code_reaches_the_register` |
| `Varovani 4` | čas tržby v budoucnosti | totéž | `101=4` + text | RF dtto |
| `Varovani 5` | čas tržby příliš v minulosti | totéž | `101=5` + text | RF dtto |
| `Varovani 6` | neplatné číslo provozovny (`id_jednotky`) | totéž | `101=6` + text | RF dtto, `warning_bad_id_jednotky_and_time` |
| `Varovani 7` | DIČ pověřujícího = DIČ poplatníka | totéž | `101=7` + text | RF dtto |
| `Varovani` s jiným kódem | (není ve specifikaci) | totéž | `101=kód` + „nezname varovani“ | RF dtto (kódy 3, 999) |
| více varování (max. 10), dlouhé texty | | všechna | `101` = kód prvního, texty za sebou, nejvýš 9 řádků po 39 znacích | RF `many_long_warnings_are_cut_to_register_limits`, `warning_bad_id_jednotky_and_time` |
| `Varovani` bez textu | | | text z českého seznamu openeet | RF `warning_bad_id_jednotky_and_time` |
| `Chyba −1` | dočasná technická chyba | uloží, posílá znovu (nové UUID, `prvni_zaslani=false`) | `001=0`, `002=` prázdné (offline) | RF `temporary_problems_go_offline`, S `offline_then_resend_with_new_uuid` |
| `Chyba 8` | technická nebo datová chyba | jako −1 | offline | RF `temporary_problems_go_offline` |
| `Chyba 2` | chybné kódování XML | zamítnuto, do `spool/rejected/` | `001=997` + „EET chyba 2: …“, **prodej neprojde** | RF `rejecting_errors_block_the_register` |
| `Chyba 3` | zpráva neodpovídá XSD | totéž | `997` + text | RF dtto |
| `Chyba 4` | neplatný podpis / certifikát | totéž | `997` + text | RF dtto, S `rejected_is_not_resent` |
| `Chyba 6` | neplatné DIČ poplatníka | totéž | `997` + text | RF dtto |
| `Chyba 7` | zpráva větší než 12 kB | totéž | `997` + text | RF dtto |
| `Chyba 0` | patří jen k ověřovacímu režimu; u ostrého odeslání nic nezaevidováno | totéž | `997` + text | RF dtto |
| `Chyba` s jiným kódem | (není ve specifikaci) | totéž, nic se neztratí | `997` + text | RF dtto (kódy 5, 999, −5) |
| `Chyba` bez textu | | | text z českého seznamu openeet | RF `error_without_text_gets_czech_meaning` |
| `Chyba` + `Varovani` | | chyba má přednost | `997`, bez 101 | RF `error_with_warnings_is_blocked` |
| SOAP Fault `Client` | požadavek je chybný | zamítnuto | `997` + text | RF `soap_client_fault_blocks` |
| SOAP Fault `Server` | chyba na straně EET | jako −1 | offline | RF `temporary_problems_go_offline` |
| bez odpovědi (timeout, DNS, spojení) | § 19: limit min. 2 s | uloží, posílá znovu | offline | RF dtto, S `offline_then_resend_with_new_uuid` |
| HTTP jiný stav než 200/500 | | jako bez odpovědi | offline | RF dtto |
| prázdné tělo, HTML, nesmysl | | jako bez odpovědi | offline | RF dtto |
| `Potvrzeni` s neplatným POK | POK musí být UUID v4 + 2 hex | jako bez odpovědi | offline | RF dtto |
| odpověď s jiným `uuid_zpravy` | patří k jiné zprávě | jako bez odpovědi | offline | RF dtto |

## Opakování a další stavy openeet

| Situace | openeet | Pokladna dostane | Test |
|---|---|---|---|
| pokladna pošle znovu zamítnutou účtenku (po CLEAR), i po restartu openeet | pošle ji znovu do EET s původním časem tržby a aktuálním nastavením | podle nové odpovědi | S `register_retry_of_rejected_sale_is_sent_again`, `receipt_paid_again_after_restart_is_one_sale`, `receipt_paid_again_uses_the_corrected_settings` |
| výpadek proudu během odesílání, pak stejná účtenka znovu | jedna tržba s původním časem | podle nové odpovědi | S `receipt_paid_again_after_power_cut_is_one_sale` |
| pokladna pošle znovu potvrzenou účtenku (stejné číslo a částka do 6 hodin, bez restartu openeet) | neposílá, vrátí stejný POK | `001=0`, `002=POK` | S `repeated_sale_is_not_sent_twice` |
| pokladna nepřevzala odpověď (odpojený kabel, vypnutá pokladna) nebo se zablokovaná účtenka doodeslala na pozadí, účtenka se platí znovu kdykoli později, i po restartu | už potvrzenou neposílá, POK si drží ve `spool/confirmed/` (nejdéle 7 dní); nepotvrzenou pošle s původním časem | `001=0`, `002=POK` | S `lost_answer_is_repeated_the_next_day`, `blocked_receipt_confirmed_in_background_is_one_sale` |
| neodeslaná tržba starší než `offline_warning_minutes` | | `101=90` + „EET OFFLINE: …“ u každé platby | S `offline_warning_after_limit`, RF `offline_warning_and_eet_warning_together` |
| nejde zapsat do `spool/` (oddíl chybí, jen pro čtení, plný, poškozený) nebo spool je v RAM | pošle normálně, neodeslanou drží v paměti | podle odpovědi EET + `101` „EET: chyba ulozeni dat na RPi …“ u každé platby | S `sale_is_saved_before_sending_and_sold_with_warning_without_storage`, `spool_in_ram_sells_with_a_warning` |
| chybná data z pokladny (číslo účtenky, částka) | neposílá | `997` „Chybna data: …“ | RF `invalid_register_data_blocks`, S `invalid_register_data_is_refused` |

## Echo test na pokladně (6000 + TYPE, ověřovací režim)

| Odpověď EET | Výpis na pokladně | Test |
|---|---|---|
| `Chyba 0` (ověřeno) | Echo OK | RF `echo_for_every_answer` |
| `Chyba 0` + `Varovani` | Echo Error <kód varování> + text (chyba v nastavení je vidět hned) | RF dtto |
| jiná `Chyba` | Echo Error 997 + text | RF dtto |
| bez odpovědi | Echo Error 999 „EET server nedostupny: …“ | RF dtto |
| certifikát prošlý | Echo Error 995 „Certifikat vyprsel“, nic se neposílá | C `echo_with_expired_certificate_is_995` |

## Spojení s EET (skutečné HTTP, `tests/http.rs`)

Ostatní testy používají falešné spojení. Tyto testy posílají opravdovou HTTP zprávu na malý zkušební
server spuštěný v testu (bez TLS; https se ověřuje ručně proti Playgroundu).

| Situace | openeet | Test |
|---|---|---|
| požadavek podle WSDL: `POST`, `SOAPAction: http://fs.gov.cz/eet/OdeslaniTrzby`, `text/xml; charset=utf-8`, podepsaná zpráva beze změny | odešle, přečte potvrzení s POK | H `request_on_the_wire_follows_the_wsdl` |
| SOAP Fault s HTTP 500 | tělo přečte: `Client` = zamítnuto (997), `Server` = offline + znovu | H `soap_fault_with_http_500_is_read` |
| HTTP 404, 502, 503 | offline, pak znovu s `prvni_zaslani=false` a novým UUID | H `other_http_status_means_send_again_later` |
| server zavěsí, odpoví ne-HTTP, nikdo neposlouchá | offline | H `broken_connections_mean_send_again_later` |
| neznámý název serveru (DNS) | offline do 3 s | H `unknown_host_gives_up_quickly` |
| server pomalejší než limit | po 2 s offline (§ 19) | H `slow_server_is_cut_off_at_the_limit` |
| `timeout_ms` pod 2000 | v kódu zvednuto na 2 s, v `openeet.toml` odmítnuto | H `limit_is_never_below_two_seconds`, `tests/config.rs` |
| každé odeslání | nové spojení (oprava chybějících FIK z 15. 12. 2026) | H `every_send_uses_a_fresh_connection` |
| tutéž účtenku posílá zároveň pokladna a opakování na pozadí | odejde jen jedna zpráva | S `same_sale_is_never_sent_twice_at_once` |

Celý program (`openeet run`) s pokladnou na skutečném terminálu (pseudo-tty místo `/dev/ttyACM0`):
echo test, prodej offline, uložení na disk: `tests/cli.rs` `run_serves_the_register_on_a_tty`.
Spojení s pokladnou (NAK, pokladna neodpovídá, useknutý požadavek, nepoužitelný požadavek, opakovaný řádek):
testy v `src/quorion/link.rs`. Pokladna, která se odpojí a znovu připojí: `tests/bridge.rs`.

## Co openeet vědomě nekontroluje

- **Podpis odpovědi `Potvrzeni`** (certifikát GFŘ od I.CA). Podle specifikace je kontrola volitelná.
- **`test="true"` v ostrém prostředí.** Takovou odpověď vrací jen Playground. openeet ji pozná (výpis `sale`
  ukáže „Playground, not valid“), ale pokladně ji předá stejně.
- **Živé chování Playgroundu u chyb a varování** se netestuje automaticky, protože z CI se na Playground
  nedostaneme. Ručně: v `openeet.toml` dejte jiné `eic_popl`, pak `./openeet -c openeet.toml sale 1 10.00`.
  Má přijít varování 1.
