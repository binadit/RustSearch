# Afhankelijkheden en procesisolatie

## RS-02 · Welke code delen de twee toepassingen?

De twee Cargo-workspaces hebben hun eigen lockfile. De Sedes-binary gebruikt
`rustsearch-facets` als lokale bibliotheek. De bibliotheek telt per veld en waarde
één keer per stabiele document-ID. De HTTP-server van RustSearch kan apart starten
en stoppen. Beide zoekpaden gebruiken Tantivy, elk met een eigen indexformaat.

| Onderdeel | Belangrijkste directe koppelingen | Grens bij hergebruik |
|---|---|---|
| `sedes-index` | Tantivy, sedes-search, sedes-contracts, sedes-store, PostgreSQL, Rayon, Tokio | De zoekvelden, Lucene-scoreberekening, geldigheidsfilters en synchronisatie horen bij de bestaande Sedes-index. Vergelijk bij extractie ook woordposities, scores en volgorde. |
| `sedes-search` | sedes-citation, sedes-contracts, sedes-store, PostgreSQL | Juridische verwijzingen, autoriteit, peildatum, opbouw van bronpassages en ontdubbeling blijven aan Sedes-zijde. |
| `sedes-semantic` | sedes-search, sedes-contracts, sedes-store, PostgreSQL, Rayon, matrixmultiply | Embeddings, HNSW en hybride zoekvolgorde vereisen een aparte proef met vast model en gecontroleerde bronfilters. |
| `Sedes-binary` | De bestaande zoekroute en rustsearch-facets | Alleen bij `include_case_facets: true` telt Sedes unieke actieve uitspraken in de directe paginatreffers op basis van de reeds opgehaalde metadata. |
| [rustsearch-core](../core/Cargo.toml) | Tantivy, rustsearch-facets, Serde, time, thiserror | De catalogus telt over de gefilterde verzameling vóór paginering. Het gekozen document- of product-ID bepaalt de eenheid. |
| [rustsearch-server](../server/Cargo.toml) | rustsearch-core, Axum, Tokio, serde_json, tempfile | Aparte loopback-API met eigen gegevensmap. De [gedeelde teller](../facets/Cargo.toml) heeft zelf geen externe afhankelijkheden. |

Controleer de actuele productieafhankelijkheden vanuit de Sedes-repository met
`cargo tree --locked -p sedes -e normal --prefix none | grep '^rustsearch-'`.
Controleer in RustSearch `cargo tree --locked -p rustsearch-server -e normal`.
De eerste boom mag alleen de teller uit RustSearch bevatten. De tweede moet
zonder Sedes-crates bouwen. Een wijziging aan de gedeelde teller vereist beide
testsuites. Sedes legt de externe Git-revisie vast in het manifest en de lockfile.

## RS-03 · Lokale proef

Draai vanuit de hoofdmap met Bash, Cargo, rustc, curl, jq en ps.

```sh
cargo build --locked -p rustsearch-server
bash benchmarks/isolation.sh
```

[De proef](../benchmarks/isolation.sh) maakt onder een eigen tijdelijke map twee
lokale catalogi met dezelfde indexnaam en dezelfde document-ID. De EAN verschilt.
Het besturingssysteem kiest vrije loopbackpoorten. De proef accepteert geen
bestaande serveradressen of gegevensmappen. Er is geen PostgreSQL-verbinding
nodig. Bij afsluiten ruimt de proef de eigen processen en tijdelijke map op.

1. De controlezoekactie moet binnen vijf seconden uitsluitend het controledocument
   opleveren. Ook de tweede catalogus moet uitsluitend zijn eigen variant vinden.
2. De proef beëindigt het tweede proces met SIGKILL en controleert de exitstatus
   en het antwoord van de controleserver.
3. Een schema van 80 velden dat eerder slaagde, wordt in een derde proces onder
   een kleine bestandsgroottelimiet geschreven. De proef verwacht een serverfout
   of een afgebroken verbinding met bevestigd SIGXFSZ. De controlezoekactie moet
   vervolgens opnieuw slagen.
4. De compiler krijgt een apart bronbestand met een verwachte compileerfout in
   de tijdelijke map. De proef controleert de specifieke fout en zoekt opnieuw
   in de controlecatalogus.

De limieten gelden alleen voor de gestarte serverprocessen. Elk krijgt 30 seconden
CPU-tijd, twee Tokio- en twee Rayon-workers en een maximale bestandsgrootte
van 65.536 Bash-blokken, bij de schrijfproef één blok. Linux begrenst daarnaast
de virtuele adresruimte op 2 GiB. De reguliere HTTP-controles breken af bij
een gemeten RSS van 512 MiB of meer. Op macOS is die steekproef de
geheugencontrole. Ze detecteert geen pieken tussen de meetmomenten.

**Gecontroleerd op macOS** — De controlezoekacties slaagden, de schrijfpoging
eindigde met SIGXFSZ en de proef doorstond ShellCheck. De Linux-uitvoering is
nog open.

**Nog te bewijzen** — De controleserver is een tweede RustSearch-instance.
Voor het geïntegreerde Sedes-zoekpad bestaat de aparte PostgreSQL-test
`search_on_the_embedded_engine_and_postgres`. Herhaal de storingen ook met
een gelijktijdige lokale Sedes-installatie, een aparte fixture-database en een
opnieuw opgebouwde juridische index. Vergelijk daarbij /readyz, treffers,
brontekst, vertraging en foutpercentage voor, tijdens en na de storing.
Beproef een echt vol volume (ENOSPC) uitsluitend op een klein begrensd
testvolume in een wegwerpomgeving. Controleer daar ook harde geheugen- en
CPU-quota, een falende Cargo-workspacebuild en herstel na procesuitval.

**Herstart op macOS** — Na SIGKILL opent de proef dezelfde gegevensmap met een
nieuw proces. De eerder bevestigde EAN 00002 bleef vindbaar en de controleserver
gaf nog steeds uitsluitend 00001 terug. De onderbreking gebeurde na bevestiging.
Uitval midden in een transactie vergt een aparte herstelproef.
