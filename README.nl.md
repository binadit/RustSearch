# RustSearch 0.1.0

[Installatie voor macOS en Linux](docs/installation.md) · [English](README.md)

Haal de code op met `git clone https://github.com/binadit/RustSearch.git` en voer `cd RustSearch` uit.

Een zelfstandige Rust-bibliotheek en lokale HTTP-server voor het indexeren en doorzoeken van JSON-documenten.
Gebruik een eigen, nieuwe datamap. De server luistert alleen op loopback en heeft geen
gebruikersauthenticatie. Gebruik hem in een vertrouwde lokale omgeving.

## Direct aan de slag met JSON

Een lege server heeft geen voorbeeldgegevens of brancheconfiguratie nodig. Start RustSearch
in deze map met Rust 1.98 en Cargo. Gebruik de volgende opdrachten op een lokale proefserver
met een nieuwe indexnaam.

```sh
cargo run --locked -p rustsearch-server -- --data ./target/demo --bind 127.0.0.1:19264
```

Voer in een tweede terminal uit.

```sh
url=http://127.0.0.1:19264/tickets
curl -fsS -X PUT "$url/_doc/1" -H 'Content-Type: application/json' \
  -d '{"subject":"Printer offline","open":true,"owner":{"team":"IT West"},"priority":3}'
curl -fsS "$url/_search" -H 'Content-Type: application/json' \
  -d '{"query":{"bool":{"must":{"match":{"subject":"printer"}},"filter":{"term":{"owner.team.keyword":"IT West"}}}}}'
curl -fsS "$url/_mapping"
```

Bij de eerste PUT op een document of de eerste PUT/POST op de bulkroute maakt
RustSearch de index aan. De eerste invoer bepaalt de velden. Een bulk met uiteenlopende
objecten combineert hun velden. Null, lege objecten en lege arrays leveren geen type.
Expliciete mappings blijven mogelijk. Strings krijgen text en een exact subveld
.keyword. Booleans en getallen krijgen boolean, long of double. Declareer datums zelf.
Het oorspronkelijke JSON-object blijft opvraagbaar via GET /{index}/_source/{id}.
Met POST /{index}/_mget en `{"ids":["1","2"]}` lees je tot 256 ID’s in volgorde
met maximaal 16 MiB antwoord. Bij een gedeeltelijke update blijven ongewijzigde
velden binnen objecten behouden. Lijsten worden als geheel vervangen.

**Grenzen van de automatische mapping**

- Nieuwe veldnamen na de eerste import vereisen een nieuwe index en herimport.
  Maak de eerste batch representatief of declareer vooraf de volledige mapping.
  De eerste import is atomair. Latere bulkaanvragen melden validatiefouten per record.
- Maximaal 256 velden inclusief subvelden, 16 padsegmenten en 128 bytes per pad.
  Een virtueel keyword boven 8192 UTF-8-bytes wordt overgeslagen. De tekst blijft bewaard.
- Objectlijsten worden per pad afgevlakt. Twee filters kunnen daardoor waarden
  uit verschillende lijstitems combineren. De OpenSearch-mapping nested wordt geweigerd.
- De filters ids en terms accepteren maximaal 4096 waarden. Gebruik strings voor ID’s.
  Voor datums zijn afzonderlijke term- en range-filters beschikbaar.

## Proeven met verschillende gegevens

Voer vanuit dezelfde map in een tweede terminal de volgende opdrachten uit (curl, jq, Node 22.13+ met node:sqlite).

```sh
bash server/demo.sh 19264
node benchmarks/catalog.mjs 19264
```

Beide proeven maken een eigen tijdelijke index aan en ruimen die na afloop op.
De tweede proef controleert 42 synthetische varianten met 61 zoekvragen.
Met een lokale OpenSearch 3.9.0 op poort 19263 voer je dezelfde test op beide uit.

```sh
node benchmarks/catalog.mjs 19264 19263
node benchmarks/write.mjs 19264 19263
node benchmarks/dynamic.mjs 19264 19263
```

De proef controleert EAN met voorloopnullen, naam, combinatie van maat, kleur en
prijsgrens, aantal resultaten, volgorde op prijs en telling per merk. De verwachte
uitkomst wordt onafhankelijk uit de oorspronkelijke records berekend.
Het is een functionele vergelijking. Snelheid en rangschikking op meerwoordvragen
vereisen afzonderlijke metingen.

## Ondersteund in deze versie

Gebruik één document per bestelbare variant. Kies keyword voor EAN, long voor
prijs in centen en text voor namen. Ook double, boolean en date zijn beschikbaar.
Het [voorbeeld](server/demo.sh) toont het exacte JSON-formaat.

- PUT, GET en DELETE op /{index} en GET op /{index}/_mapping.
- PUT, GET en DELETE op /{index}/_doc/{id}, POST op /{index}/_update/{id}.
- PUT en POST op /{index}/_bulk met NDJSON voor één index. Gebruik index of delete met
  één actie per ID. Bij een ongeldig veldtype krijgen alleen de betrokken documenten
  status 400. Controleer altijd errors en items, ook na HTTP 200. Ongeldige
  actieopbouw, dubbele ID’s en syntactisch ongeldige JSON stoppen de hele batch.
  De bibliotheek houdt daarnaast de atomaire methode bulk beschikbaar.
- GET en POST met JSON op /{index}/_search en /{index}/_count. Onder meer match_all,
  match, multi_match, term, range en bool met must en filter. Tekst zoekt alle
  woorden. Een enkele sorteersleutel en terms-tellingen zijn beschikbaar.
- Facetten tellen unieke documenten per waarde over de gefilterde treffers vóór
  paginering. Maximaal 16 velden en 100.000 treffers bij een facetvraag.
  Gebruik distinct_by voor één productsleutel per variant of voeg onder terms
  een cardinality toe om beide aantallen naast elkaar op te vragen. Alle cardinality-
  tellingen in één verzoek gebruiken hetzelfde keyword-veld. Ontbrekende waarden
  worden overgeslagen en lijsten ontdubbeld. De HTTP-sleutels zijn tekst.

Voorbeeld van aggregaties bij een mapping met brand en model als keyword:

```json
{"size":0,"aggs":{"brands":{"terms":{"field":"brand"},"aggs":{"models":{"cardinality":{"field":"model"}}}}}}
```

Per merk staat het aantal varianten in doc_count en het aantal unieke modellen in
models.value. Bij grote aantallen kan OpenSearch een benadering geven. RustSearch
geeft binnen de limieten een exacte telling en weigert een te brede opdracht.

De API dekt een deel van OpenSearch. Gebruik het [plan](docs/plan.md) voor de resterende
functies zoals nested-query’s, replicatie, migratie en rechten. De repository is openbaar. Er is nog geen opensourcelicentie verleend.

## Sedes

De Sedes-build neemt alleen rustsearch-facets op een vastgelegde Git-revisie op. De zoekserver
en de catalogusindex draaien onafhankelijk. MCP search en POST /v1/search aanvaarden
het optionele veld include_case_facets. Voorbeeld:

```json
{"query":"Haviltex","include_case_facets":true}
```

case_facets.scope is page_hits. De telling betreft unieke actieve uitspraken in de
directe resultaten van de huidige pagina. courts, legal_areas en decision_years
laten ontbrekende waarden weg. Eén uitspraak kan in meerdere rechtsgebieden vallen.
Tel pagina's niet bij elkaar op. Conclusies, OCR, alternatieve en gerelateerde
treffers tellen niet mee. Bij weglaten van het veld vervalt de extra berekening.

## Controle

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Genereer het API-register uit een lokale checkout van de
[OpenSearch-specificatie](https://github.com/opensearch-project/opensearch-api-specification/tree/1687111aaf6d3983811be203b021bfb3fbd814b6)
met Ruby 3. De referentie bevat ook plug-ins en routes buiten versie 3.9.0.

```sh
ruby docs/coverage.rb /pad/naar/opensearch-api-specification > target/coverage.json
```

Met `./check.sh` draai je de controles, de audit, de [isolatieproef](docs/isolatie.md) en de vergelijkingsproeven op een tijdelijke poort.
De server begrenst nieuwe indexen tot 32, verzoeken tot 8 MiB en gelijktijdige taken tot 16.

Voor een geïsoleerde belastingsproef met 100.000 synthetische varianten, tien
gelijktijdige aanvragen en 1.000 gecontroleerde zoekacties gebruik je:

```sh
cargo build --release --locked -p rustsearch-server
node benchmarks/load.mjs 10 1000
```

De mix bestaat uit exacte codes, tekst, filters met sortering en facetten voor
kleine series. Dit meet geen brede aggregaties over het volledige assortiment.

### Korte pieken

Als alle 16 taken bezet zijn, kunnen maximaal 160 zoek- of telverzoeken met
een body van hoogstens 64 KiB maximaal 250 ms wachten op een vrije plek.
Daarna volgt HTTP 429. Grotere verzoeken en mutaties krijgen bij volle bezetting
direct 429. De wachttijd geldt uitsluitend vóór uitvoering. Begrens het aantal
gelijktijdige imports aan de clientzijde. De wachtrij zit alleen in de lokale
RustSearch-server.

### Brede tellingen en officiële client

Met `RUSTSEARCH_WIDE=1 node benchmarks/load.mjs 1 10` meet je op de releasebuild
een telling van alle 100.000 varianten en unieke codes per kleur. Het script
controleert de tien groepen afzonderlijk.

Optionele vergelijking met de officiële JavaScript-client. Houd de client buiten
de Rust-workspace. Gebruik alleen tijdelijke lokale testservers.

```sh
clientdir=$(mktemp -d)
npm install --prefix "$clientdir" --ignore-scripts --no-audit --no-fund @opensearch-project/opensearch@3.10.0
NODE_PATH="$clientdir/node_modules" node benchmarks/client.cjs 19264 19263
```
