# RustSearch — ontwikkelplan voor vervanging van OpenSearch en integratie met Sedes

**Doel** — Bouw RustSearch in [binadit/RustSearch](https://github.com/binadit/RustSearch) uit tot een zelfstandig inzetbare zoekmachine in Rust. Een klant moet zijn OpenSearch-toepassing kunnen overzetten, controleren en terugdraaien. Bruikbare verbeteringen gaan in dezelfde ontwikkelronde naar Sedes. RustSearch moet zonder aangeleverde branchegegevens werken. De eerste proeven combineren documenten, tickets, metingen, een productcatalogus en een concrete verbetering voor juridisch zoeken.

**Status op 14 december 2026** — Ontwikkelplan. De bestaande Sedes-kern gebruikt Tantivy en heeft onder meer BM25, synoniemen, woordgroepen, filters, markering van treffers en lokale indexwissels. Het schema, de rechtspraakvelden en een deel van de opslag zijn gekoppeld aan Sedes. De eerdere vergelijking met OpenSearch geldt voor de destijds geteste Sedes-vragen. De afvinklijst en de proefverslagen onderaan tonen de voortgang van de zelfstandige versie.

# Wanneer is OpenSearch volledig vervangbaar?

Leg eerst de exacte referentie vast. Begin met OpenSearch 3.9.0 als historische Sedes-referentie. Voeg de versie, clients, instellingen en plug-ins van de eerste pilot toe. Houd per versie drie resultaten apart bij.

- **Zoektoepassing** — De klant kan dezelfde gegevens invoeren en dezelfde werkzaamheden uitvoeren. Leg elke benodigde aanpassing vast.

- **Directe API-vervanging** — De bestaande applicatie doorloopt alle afgesproken scenario’s met alleen een ander adres en passende toegangsgegevens. Documenteer het opnieuw indexeren en eventuele omzetting van gegevens apart.

- **Volledige vervanging voor de vastgelegde versie** — Ook beheer, autorisatie, uitval, herstel, dashboards, klantenkoppelingen en alle geïnventariseerde uitbreidingen zijn getest. Een ontbrekende functie, onbekende afwijking of vereiste externe Java-component blijft zichtbaar als open punt.

Maak de dekking controleerbaar met een automatisch bijgewerkt register. Importeer de officiële specificatie op een vaste Git-revisie. Vul deze aan met instellingen, gedragsregels, plug-ins en gebruiksscenario’s die daarin ontbreken. Vergelijk bij elke nieuwe upstreamversie de verschillen. [API-specificatie](https://github.com/opensearch-project/opensearch-api-specification) · [API-referentie](https://docs.opensearch.org/latest/api-reference/) · [Plug-ins](https://docs.opensearch.org/latest/install-and-configure/plugins/)

Registreer per onderdeel een ID, versie, route of functie, parameters, verwachte uitkomst en foutgedrag, eigenaar, afhankelijkheden, test, bewijs, afwijking, Sedes-toepassing en terugdraaipad. Status loopt van open via gebouwd en getest naar vrijgegeven. Toon exacte aantallen per onderdeel. Ongeteste en uitgesloten functies blijven zichtbaar. Een vervangende implementatie met andere API telt alleen als functionele dekking.

# Vaste werkwijze voor Sedes

- [ ] **Bij ontwerp** — Benoem per taak één klantvraag en de verwachte winst. Maak bij nut voor Sedes meteen een gekoppelde integratietaak. Leg bij ontbrekend nut kort de reden vast.

- [ ] **Bij bouw** — Schrijf eerst een falende test. Lever de generieke functie én de Sedes-integratie in dezelfde ontwikkelronde. Houd de vorige zoekroute beschikbaar met een schakelaar per functie. Voeg alleen compatibele velden toe aan MCP en REST.

- [ ] **Bij beoordeling** — Vergelijk oud en nieuw op dezelfde gegevens. Behoud brontekst, vindplaats, ECLI, CELEX, BWB, artikel, lid, r.o., peildatum, citaattoeschrijving en toegangsrechten. Bij een technische omzetting moeten resultaten en volgorde gelijk blijven. Onderzoek elke afwijking.

- [ ] **Bij gewijzigd zoekgedrag** — Vereis verbetering van nDCG@10 op zowel afstemdeel als een vooraf apart gehouden 30%. Geen vraagtype mag meer dan 0,01 dalen. De hoofdset mag hooguit 0,01 dalen. Houd exacte verwijzingen en citaten foutloos op de gecontroleerde set. Bij onvoldoende bewijs blijft de nieuwe route uit.

- [ ] **Bij uitrol** — Draai de eigen RustSearch-tests en in de Sedes-repository scripts/check.sh --integration. Push met SEDES_REQUIRE_INTEGRATION=1 en verifieer de remote commit. Test eerst geïsoleerd, dan met begrensde schaduwverzoeken zonder opslag van klantvragen. Activeer na een geslaagde proef voor een kleine groep en daarna voor iedereen. Controleer /readyz, zoekfouten, vertraging en actualiteit vóór en na elke stap.

- [ ] **Bij regressie** — Schakel direct terug, herstel de vorige indexverwijzing en verwerk achterstallige wijzigingen vanaf het bewaarde controlepunt. Bewaar de oude index tot na een geslaagde herstelproef. Leg release, metingen en herstelactie vast in het eigen draaiboek van de afnemer. Sluit een nuttige functie pas af met bewijs van klantgebruik of een benoemde blokkade en herbeoordeling.

# Bouwvolgorde en opleverproeven

## 0 · Veilig beginnen

- [x] **RS-01** — Gebruik een eigen Cargo-workspace met eigen lockfile, versie, tests, core, server, CLI, voorbeelden, benchmarks en documentatie. Controleer met cargo metadata dat de generieke kern zelfstandig bouwt en geen Sedes-crates nodig heeft.

- [ ] **RS-02** — Leg de afhankelijkheden van sedes-index, sedes-search en sedes-semantic vast. Verplaats per bewezen module de generieke logica naar één gedeelde implementatie. Houd juridische rangschikking, bronadapters, machtigingen en databasekoppelingen aan Sedes-zijde. Laat Sedes alleen expliciet gekozen, geteste versies inbouwen.

- [ ] **RS-03** — Maak een afzonderlijke testomgeving met eigen indexpaden, database, poorten en limieten voor CPU, RAM en schijf. Controleer dat een gestopte RustSearch-server, volle testschijf en mislukte experimentele build de normale Sedes-route ongemoeid laten.

- [ ] **RS-04** — Bouw een vergelijkingsprogramma dat dezelfde vaste invoer tegen OpenSearch en RustSearch uitvoert. Bewaar versies, datasets, instellingen en resultaten. Vergelijk ook foutcodes, ontbrekende waarden, sortering en gedeeltelijke fouten. Maskeer uitsluitend vooraf vastgelegde variabele waarden zoals uitvoeringstijd.

## 1 · Eerste werkende toepassing

- [ ] **RS-05** — Ondersteun eigen indexen, mappings, tekst, exacte codes, getallen, valuta in kleine eenheden, datums, booleans, lijsten, objecten en geneste varianten. Leg vast hoe null, ontbrekende waarden, dubbele waarden en schemawijzigingen werken.

- [ ] **RS-06** — Lever aanmaken, ophalen, vervangen, gedeeltelijk wijzigen, verwijderen en bulkimport van JSON/NDJSON. Test gelijktijdige updates, versies, herhaling, gedeeltelijke fouten, herstart en hervatting zonder dubbele records.

- [ ] **RS-07** — Test zonder vooraf opgegeven productschema met uiteenlopende JSON-documenten, waaronder boeken, tickets, sensormetingen en catalogi. Een klantexport is geen vereiste. Gebruik minstens 50 beoordeelde zoekvragen verspreid over meerdere domeinen. Een EAN met voorloopnul vindt precies de juiste verpakking. Een model staat boven accessoires. Een zwarte schoen in maat 42 en een witte in maat 43 leveren samen nul treffers voor zwart in maat 43.

- [ ] **RS-08** — Lever filters, bereik, sortering en aantallen per merk, prijs, maat en voorraad. Vergelijk met een onafhankelijke databasequery. Test expliciet het verschil tussen tellen per variant en per product.

- [ ] **RS-09 · Eerste Sedes-integratie** — Hergebruik de tellingen voor aantallen per instantie, rechtsgebied en jaar. Tel unieke uitspraken, ook bij meerdere treffers per uitspraak. Test dat filters, peildatum en toegangsrechten doorwerken in alle aantallen. Geef de aantallen op verzoek mee aan MCP en REST.

**Eerste beslismoment** — Laat een ontwikkelaar de catalogus zelfstandig importeren en doorzoeken. Toon de resultaten naast OpenSearch en demonstreer de nieuwe tellingen in Sedes. Leg vast waar migratie nog aanpassingen vereist.

## 2 · Zoeken en relevantie

- [ ] **RS-10** — Bouw configureerbare taal- en woordanalyse, accenten, samenstellingen, synoniemen, stemming, exacte termen, woordgroepen en nabijheid. Ondersteun veldgewichten, BM25, booleaanse combinaties, minimumaantallen, scorefuncties en uitleg per treffer.

- [ ] **RS-11** — Voeg prefixen, autocomplete, typefouttolerantie, jokertekens, reguliere expressies en suggesties toe met begrensd rekenwerk. In Sedes mogen verkeerd gespelde wetsnamen kandidaten opleveren. Een foutieve ECLI of artikelverwijzing mag nooit stilzwijgend als juist worden bevestigd.

- [ ] **RS-12** — Test geneste zoekvragen, ouder-kindrelaties, geografisch zoeken, markering, groepering, inner hits, stabiele paginering, point-in-time, scroll, zoektemplates, opgeslagen zoekvragen en percolatie. Controleer in Sedes de koppeling tussen gemarkeerde tekst en de oorspronkelijke rechtsoverweging.

- [ ] **RS-13** — Implementeer statistieken, unieke tellingen, histogrammen, tijdzones, samengestelde en geneste aggregaties en berekeningen over uitkomsten. Benoem bij benaderingen de foutmarge. [Aggregaties](https://docs.opensearch.org/latest/aggregations/)

- [ ] **RS-14** — Integreer vectoropslag, k-NN, gefilterd en hybride zoeken, herordening, modelversies en herindexering. Meet terugvindbaarheid tegen exacte buren. Test in Sedes feitelijke vragen met andere woorden dan de bron en controleer tegelijk de exacte verwijzingen. [Vectorzoeken](https://docs.opensearch.org/latest/vector-search/)

## 3 · Server, compatibiliteit en gegevensstromen

- [ ] **RS-15** — Lever een zelfstandig uitvoerbaar bestand, Docker-image, CLI en REST-server. Begin met indexbeheer, _bulk, _search, _msearch, _count, _analyze, _explain en _reindex. Werk daarna alle resterende registerregels af. Onbekende opties geven een herkenbare fout.

- [ ] **RS-16** — Test officiële clients voor Python, JavaScript en Java vanuit ongewijzigde voorbeeldapplicaties. Controleer headers, authenticatie, compressie, time-outs, annuleren, foutobjecten en versieonderhandeling. Houd Java-clients en de referentieserver in de testomgeving.

- [ ] **RS-17** — Bouw aliases, dynamische mappings, templates, ingest- en zoekpipelines, scripts met begrensde uitvoering, datastromen, rollover en bewaarbeleid. Test JSON, CSV, PostgreSQL, MySQL en wijzigingen tijdens import. Behandel verwijderingen en wijzigingen buiten volgorde.

- [ ] **RS-18** — Bied een optionele MCP-interface met vaste invoerschema’s, beperkte rechten en resultaatlimieten. Test dezelfde filters en rechten via alle interfaces. Houd de Sedes-toolcontracten zelfstandig.

## 4 · Betrouwbaarheid en beheer

- [ ] **RS-19** — Regel vóór externe toegang TLS, authenticatie, sleutelrotatie, rollen, identiteitssystemen, index-, document- en veldrechten, scheiding van klanten en auditregistratie. Test ook tellingen, suggesties, caches en foutmeldingen op gegevensscheiding. Log standaard geen zoektekst.

- [ ] **RS-20** — Test gelijktijdig lezen en schrijven, duurzaam transactielog, refresh, flush, segmentbeheer, corruptiedetectie en atomair wisselen. Onderbreek de testinstallatie tijdens schrijven, samenvoegen en herbouw. Controleer alle bevestigde mutaties na herstel.

- [ ] **RS-21** — Lever clusterbeheer, verdeling van indexen, replica’s, verkiezing van een beheerder, quorum, herverdeling, herstel van knooppunten, upgrades per server, zoeken en replicatie tussen clusters. Test netwerkonderbreking en verlies van een server tijdens schrijven. [Clusterbeheer](https://docs.opensearch.org/latest/tuning-your-cluster/)

- [ ] **RS-22** — Implementeer momentopnamen, incrementele back-ups, externe opslag en herstel op een leeg cluster. Meet hersteltijd en mogelijk gegevensverlies. Test terugkeer naar de vorige versie met behoud van nieuwe mutaties.

- [ ] **RS-23** — Lever status, metriek, waarschuwingen, taakbeheer, wachtrijlimieten, geheugenbewaking en afremmen bij overbelasting. Geef Sedes voorrang voor klantverzoeken tijdens indexwerk. Test herhaalde storingen en automatisch herstel.

- [ ] **RS-24** — Controleer per referentieversie ook Dashboards en opgeslagen weergaven, SQL/PPL, rapportages, log- en traceanalyse, waarschuwingen, anomaliedetectie, beveiligingsanalyse, ML en extensies. Inventariseer ook eigen plug-ins van klanten. Leg per uitbreiding vast of de bestaande koppeling werkt of een omzetting nodig is. Test migratie van configuratie en gebruikersrechten afzonderlijk.

## 5 · Migratie, bewijs en publicatie

- [ ] **RS-25** — Bouw een alleen-lezen migratiescan. Rapporteer vooraf incompatibele mappings, scripts, analyzers, plug-ins en instellingen. Exporteer naar een gedocumenteerd tussenformaat. Controleer aantallen, inhoudshashes, verwijderingen, rechten en wijzigingen tijdens de overdracht.

- [ ] **RS-26** — Laat beide systemen parallel draaien met één gezaghebbende gegevensbron. Vergelijk antwoorden, haal laatste wijzigingen in en schakel verkeer stapsgewijs om. Draai een volledige proef terug inclusief mutaties van na de wissel. Bewaar de oude omgeving tot de klant de migratie accepteert.

- [ ] **RS-27** — Vergelijk op gelijke hardware 100.000, 1 miljoen, 10 miljoen en 50 miljoen documenten, met koude en warme cache en tijdens import of herbouw. Meet bij 1, 10, 25, 50, 100 en 150 gelijktijdige aanvragen. Voer 1.000 alleen als afzonderlijke stresstest in de testomgeving uit.

- [ ] **RS-28** — Rapporteer p50, p95, p99, fouten, doorvoer, CPU, piekgeheugen, indexgrootte, bouwtijd en tijd tot een wijziging vindbaar is. Herhaal minimaal drie keer. Voor Sedes blijft 80 ms p95 voor zoeken een streefwaarde. Gebruik 60% zoeken, 15% onderzoek en 25% opvragen. Stop uitrol bij reproduceerbare verslechtering van klantprestaties of foutpercentage.

- [ ] **RS-29** — Laat een externe pilot zowel installatie als migratie en herstel uitvoeren met de handleiding. Publiceer per versie de geteste dekking, bekende afwijkingen en reproduceerbare metingen. Geef aparte conclusies voor catalogus, documentzoeken en volledige platformmigratie.

- [ ] **RS-30** — Controleer de zelfstandige repository met een zelfstandige build vanuit een lege werkmap, handleiding, voorbeeldgegevens, versiebeleid, beveiligingsmeldpunt en onderhoudsafspraken. Controleer herkomst, NOTICE, licenties van afgeleide code, woordenlijsten en modellen. Beoordeel Apache 2.0 als kandidaat. De repository is openbaar. De licentiekeuze staat nog open.

# Start van de eerste ontwikkelronde

Begin met RS-01 t/m RS-04. Bewaar bij de eerste implementatie dit plan en het dekkingsregister onder docs/ en verwijs ernaar vanuit de Sedes-roadmap. Voer daarna RS-05 t/m RS-09 samen uit. De eerste demonstratie laat één productvariant vinden en toont in Sedes hoeveel unieke uitspraken per instantie bij een zoekvraag horen.

## Stand van de eerste implementatie

RS-01 is uitgevoerd. Voor RS-02 t/m RS-09 en RS-15 is een eerste werkende selectie
beschikbaar. Zie [gebruik, beperkingen en proeven](../README.md). De catalogus is synthetisch.
De proef op OpenSearch 3.9.0 en RustSearch 0.1.0 gaf bij 61 van 61 verzoeken de
verwachte aantallen, gesorteerde ID's en merkverdeling. Scores en foutsemantiek zijn
hiermee nog niet vergeleken. Drie lokale runs met 100.000 synthetische varianten,
10 gelijktijdige verzoeken en telkens 10.000 controles gaven 0 fouten, p95 van 3,22
tot 23,44 ms. De belasting van de gedeelde Mac varieerde. Dit is geen snelheidsvergelijking.
Voor Sedes omvat RS-09 de directe treffers op de huidige pagina. Tellingen over de hele
resultaatset, een onafhankelijke pilot, gedistribueerd beheer en volledige compatibiliteit staan open.

### Tweede proefronde op 14 december

- RS-02 en RS-03 · [Afhankelijkheden en uitvalproef](isolatie.md). De lokale
  macOS-controle bleef werken bij uitval van de tweede catalogusserver.
- RS-04 en RS-06 · Dezelfde schrijfproef gaf op OpenSearch 3.9.0 en RustSearch
  vier geldige records en één veldfout. Herhaling hield het aantal gelijk.
  GET en DELETE van een ontbrekend ID gaven 404. Zie [schrijfproef](../benchmarks/write.mjs).
  Versieconflicten, dubbele ID’s binnen één bulk en volledige foutobjecten blijven open.
- RS-08 · Beide servers doorstonden opnieuw de 61 catalogusvragen en acht
  [SQLite-vergelijkingen](../benchmarks/catalog.mjs) voor voorraad, prijsgrenzen,
  paginering, sortering, varianten en unieke modellen per merk.
- RS-09 · De paginatellingen zijn gecontroleerd via MCP en REST in Sedes
  0.7.74.

### RS-23 · Lokale belastingproef met begrensde wachtrij

Op 14 december 2026 op de gedeelde Mac, releasebuild, 100.000 synthetische
varianten per run, 100 opwarmvragen en 2.500 gemeten vragen per rij na wijziging.
Herhaal vanuit rustsearch met `node benchmarks/load.mjs 150 2500` en vervang
150 door het gewenste aantal gelijktijdige verzoeken. De nulmeting bij 10 gebruikte
10.000 verzoeken, de overige nulmetingen elk 2.500.

| Gelijktijdig | HTTP 429 vóór | Fouten na | p50 na (ms) | p95 na (ms) | p99 na (ms) |
|---:|---:|---:|---:|---:|---:|
| 10 | 0% | 0% | 1,94 | 2,80 | 3,69 |
| 25 | 0% | 0% | 1,70 | 3,90 | 4,87 |
| 50 | 3,92% | 0% | 3,58 | 7,66 | 10,82 |
| 100 | 21,20% | 0% | 8,57 | 14,05 | 22,13 |
| 150 | 23,80% | 0% | 13,85 | 28,11 | 31,88 |

De lokaal gemeten mix bestaat uit korte catalogusvragen. Meet brede tellingen,
gelijktijdige mutaties en een langdurige overbelasting apart. De meting zegt
niets over de capaciteit van een productieserver.

### Generieke JSON en clientcompatibiliteit op 14 december

RS-07 gebruikt onafhankelijk beoordeelbare testgevallen uit verschillende
domeinen. Er is geen klantbestand nodig. Dezelfde releasebuild en een lokale
OpenSearch 3.9.0 doorstonden de volgende proeven.

- [Tickets en sensoren](../benchmarks/dynamic.mjs) · 15 vragen zonder vooraf
  gedefinieerd schema. Ook gecontroleerd op behoud van JSON, gedeeltelijk
  bijwerken van een object zonder verlies van aangrenzende velden en het
  ophalen van meerdere documenten met ontbrekende en herhaalde ID’s.
- [Boeken](../benchmarks/client.cjs) · De officiële JavaScript-client 3.10.0
  doorliep met alleen een andere poort aanmaak, bestaan, indexeren, ophalen,
  bulk via PUT, zoeken, wijzigen, verwijderen en tellen.
- [Filters](../benchmarks/write.mjs) · Ook lijsten met termen en document-ID’s,
  lege lijsten, dubbele waarden en doorsnedes. De 61 catalogusvragen en acht
  vergelijkingen tegen SQLite zijn opnieuw uitgevoerd.
- [Belasting](../benchmarks/load.mjs) · Bij 150 gelijktijdige korte vragen
  2.500 juiste antwoorden, p95 37,37 ms. Een brede telling van alle 100.000
  varianten met unieke codes per kleur gaf 10/10 juiste antwoorden, mediaan
  149,36 ms met één gelijktijdig verzoek. Deze kleine steekproef op een gedeelde
  Mac is geen prestatiegarantie.

RS-17 is gedeeltelijk uitgevoerd. De eerste invoer bepaalt de mapping. Ontwerp
voor latere uitbreidingen een duurzaam schema per indexgeneratie. Test nieuwe
velden tijdens gelijktijdig lezen en schrijven, herstel na procesuitval,
conflicterende types en herstart. Vermijd een volledige synchrone herbouw bij
elk nieuw veld. Afgevlakte objecten bieden nog geen nested-query’s.

Het register rapporteert 14 gedeeltelijk vergeleken methode/pad-combinaties.
Het telt geen volledige API-dekking. De overige routes, clientvarianten en
plug-ins blijven afzonderlijk te toetsen.
