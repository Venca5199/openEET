# EET 2.0 API: what a client must do (checked 5 Dec 2026)

Sources (all official, eet.gov.cz "Dokumenty a návody" page, https://eet.gov.cz/cs/o-eet/dokumenty-k-eet-2-0):
- Interface spec "Formát a struktura údajů … a popis datového rozhraní" v1.2, 25 Aug 2026 (EET_popis_rozhrani_v1.2.pdf, EN version v1.2a)
- Field guide "EET_popis_polozek_datove_zpravy.pdf" v1.0, 5 Oct 2026
- Access/operating info: production v1.2 (11 Nov 2026), playground v1.2
- EETXMLSchema.xsd and EETServiceSOAP.wsdl, interface version 4.1 (copies in this folder)
- Sample signed request CZ00000019.eet.v4.req.xml; playground certificates CAEET_Playground_2026_v1.zip
- Law 180/2026 Sb. (§§ 17–20)

## Certification of the software
None. No approval, registration or certification of cash-register software or hardware exists in EET 2.0. Duties sit on the taxpayer: register evidence units (provozovny) and generate a cashier certificate (.p12) in DIS+ on MOJE daně. Playground is for developers; its POK is not valid.

## Transport
- SOAP 1.1, document/literal, one operation `OdeslaniTrzby`, SOAPAction `http://fs.gov.cz/eet/OdeslaniTrzby`
- HTTPS, TLS 1.2+, no client TLS certificate; HTTP/1.1; Content-Type `text/xml; charset=utf-8`
- Production: `https://trzbyeet.gov.cz/eet/services/EETServiceSOAP/v4` (sales from 1 Jan 2027 00:00)
- Playground: `https://pg.trzbyeet.gov.cz/eet/services/EETServiceSOAP/v4` (sales from 1 Jul 2026)
- Use DNS name, not IP. Maintenance window usually Thursday 20:00–06:00. Message limit 12 kB. ASCII 9,10,13,32–126 only.

## Signing (WS-Security 1.1 + XML-DSig)
- Only `soap:Body` is signed (wsu:Id on Body, Reference URI="#id"). Nothing else may be signed; no Timestamp, no WS-Addressing.
- C14N: exclusive `http://www.w3.org/2001/10/xml-exc-c14n#` (sample uses InclusiveNamespaces PrefixList "v4" for the transform, "soapenv v4" for SignedInfo)
- Digest SHA-256, signature RSA-SHA256
- Cashier X.509 cert in `wsse:BinarySecurityToken` (X509v3, Base64Binary), referenced from KeyInfo via SecurityTokenReference
- `eic_popl` must equal the EIČ in the cert CN (else warning 1)
- Cert: RSA 2048, 366 days, CN = EIČ, from CA EET (DIS+). Production CRLs: https://ca.caeet.gov.cz/crldp/rcaeet.crl, https://ca.caeet.gov.cz/crldp/subca_2026.crl
- Response Potvrzeni is signed by a GFŘ cert from I.CA (verify optional); Chyba is unsigned.

## Message fields (all XML attributes)
Header `Hlavicka`: `uuid_zpravy` (new UUID v4 on EVERY attempt), `dat_odesl` (send time), `prvni_zaslani` (true first attempt, false retries), `overeni` (optional, true = verification mode, nothing stored).
Body `Data`:
| field | req | format | source |
|---|---|---|---|
| eic_popl | yes | CZ + 8–10 digits | config (taxpayer DIČ) |
| eic_poverujiciho | no | CZ + 8–10 digits | config, only for delegated recording |
| povereni_vice_popl | no | bool | config, rare |
| id_jednotky | yes | 1–999999999 | config (evidence unit number from DIS+) |
| id_pokl | yes | `[0-9a-zA-Z.,:;/#\-_ ]{1,20}` | config or register number |
| porad_cis | yes | same charset, 1–25 | **register** (receipt number) |
| dat_trzby | yes | `YYYY-MM-DDThh:mm:ss+01:00` | **register** (time of payment) |
| celk_trzba | yes | `-?\d+\.\d\d`, ±99,999,999.99, no -0.00 | **register** (total incl. VAT, CZK) |
| urceno_cerp_zuct | no | amount | register, prepaid card/e-wallet top-up only |
| cerp_zuct | no | amount | register, payment drawn from prepaid card only |
No items, no VAT breakdown, no payment-method split, no PKP/BKP security codes.

## Response
`Odpoved/Hlavicka(uuid_zpravy, dat_prij|dat_odmit)` + `Potvrzeni(pok, test)` or `Chyba(kod, test, text)` + 0–10 `Varovani(kod_varov, text)`.
POK = UUIDv4 + "-" + 2 hex (39 chars); playground ends "-ff".
Errors: -1 temporary (resend later), 0 verification OK, 2 bad encoding, 3 XSD invalid, 4 bad signature, 6 bad EIČ, 7 >12 kB, 8 not processed (technical/data). Also possible: SOAP fault or no response.
Warnings: 1 EIČ≠cert, 2 bad eic_poverujiciho, 4 dat_trzby in future (>2 h), 5 dat_trzby too old, 6 id_jednotky format, 7 eic_poverujiciho = eic_popl.

## Timing and retries (law §§ 19–20 + field guide)
- Send no later than the sale itself (card: no later than the payment order). No batching.
- Response time limit set by the taxpayer, at least 2 s. If exceeded or offline: send without delay once the cause ends, at most 48 h after the sale.
- Retry = same Data, new uuid_zpravy, new dat_odesl, prvni_zaslani=false, until a POK comes back.
- Storno/return = new message with negative celk_trzba, own new porad_cis, dat_trzby = refund time.
- Discounts: send only what was received. Cash rounding: send the amount actually received.
- Receipt not required by EET; POK is the proof.

## What the register (Quorion via RS232) must give us per sale
Must: receipt number (porad_cis), date+time of payment (dat_trzby), total paid in CZK incl. VAT (celk_trzba, negative for storno/return).
Nice: register/terminal number (id_pokl, else config), flag "void/return".
Optional: prepaid top-up / prepaid draw amounts (only if such cards are used).
Back to register: OK + POK, or "queued (offline)", or error code + text.
