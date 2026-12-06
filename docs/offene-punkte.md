# RawGraph – Offene Fragen und bekannte Mängel

Stand: 30.11.2026. Was gebaut ist, steht im [Benutzerhandbuch](user-guide.md) und im [CHANGELOG](../CHANGELOG.md); die Planung in [Anforderungen und Fahrplan](roadmap.md), die Nodes in der [Node-Liste](node_structure.md).

Ziel ist, dass diese Datei leer wird: Ein Punkt verschwindet, sobald er beantwortet, behoben oder gebaut ist.

## 1. Offene Fragen

Antworten bitte mit der Nummer. Wo ein Vorschlag steht, reicht „Vorschlag“.

| Nr. | Frage | Mein Vorschlag |
|---|---|---|
| 3 | Darf ich das Programm selbst mit Maus und Tastatur bedienen? Das übernimmt für einige Minuten deinen Bildschirm und braucht deine Freigabe am Rechner. Ohne das bleibt alles Interaktive ungeprüft (siehe Abschnitt 3). | Ja, zu einem Zeitpunkt, den du nennst. |
| 17 | Wo soll die Projektdatei liegen? Bisher dort, wo du speicherst. | So lassen. |
| 18 | Welche CPU hat der Hauptrechner (RTX 5090, 128 GB)? | – |
| 19 | HDR-Ziel ist PQ (HDR10). Welche Spitzenhelligkeit hat dein HDR-Monitor? | 1000 Nits, falls unbekannt. |
| 21 | macOS und Linux stehen als Pflicht in den Anforderungen. Auf welchem Gerät lässt sich das prüfen, und bis wann? | Sobald ein Mac oder Linux-Rechner mit Rust bereitsteht. |
| 22 | Lizenz: Die RAW-Bibliothek `rawler` steht unter LGPL-2.1 und ist fest in die exe gelinkt. Bei Weitergabe entstehen Pflichten; das Paket beantwortet sie nur mit einem Quelltext-Angebot. Bleiben wir dabei? | Vorerst ja; vor einem Verkauf neu entscheiden. |
| 23 | Die Standard-Helligkeit für RAW ist an deinen zwölf Beispielen gemessen (+1,6 Blenden, dazu der Wert aus der Datei). Canon liegt rund 0,2 Blenden über Sony. Soll es einen Wert je Kamera geben? | Ja, sobald mehr Beispiele je Kamera vorliegen. |
| 27 | Lens Correction „Auto“ nutzt die Korrekturdaten in der Datei; die gibt es nur bei Sony-DNG. Soll eine Objektivdatenbank dazu (Lensfun: Programmteil LGPL-3, Daten CC-BY-SA)? | Ja, als eigene Welle. |
| 29 | Zusammenarbeit: Projektdatei im geteilten Ordner mit Revisionsprüfung (gebaut) oder später ein Datenbank-Server? Die Abwägung steht in [project-format.md](project-format.md). | Vorerst geteilter Ordner; Server erst bei echtem Mehrbenutzer-Bedarf. |

## 2. Bekannte Mängel

- **Layer nur im Modus „Match“.** „All combinations“ ist sichtbar, aber ausgegraut.
- **Zoom-Details:** Der einzelne Viewer lädt bei Bedarf mehr Auflösung nach; Split View vergrößert weiterhin die Vorschau.
- **Viewer-Anfasser in Split View:** Verlauf, Vignette, Bewegungsrichtung und Weißabgleich gehen in beiden Hälften. Pinsel, Zuschnitt und Ausrichten gehen nur im einzelnen Viewer. Die Weißabgleich-Pipette ist in Split View nicht automatisch getestet.
- **Individual-Modus mit mehreren gewählten Fotos:** Regler, Auswahlfelder und Viewer-Anfasser wirken auf alle gewählten Fotos. Kurven, Pinselstriche, Zuschnitt und Verlaufsstopps ändern weiterhin nur das Foto im Viewer.
- **Lens Correction „Auto“** wirkt nur bei Sony-DNG; ob sie genau wie bei Adobe sitzt, ist nicht gegengeprüft.
- **AVIF ist langsam:** 3–5 s je Bild bei Langkante 2048, rund 7,5 s bei 24 Megapixeln. Adobe RGB geht als AVIF nicht. AVIF-Pixel sind nicht durch Zurücklesen geprüft.
- **Exportierte Farbprofile** sind durch Tests belegt, aber in keinem farbverwalteten Betrachter angesehen.
- **Nicht alles läuft auf der GPU:** u. a. Layer, Lens Correction, Rauschminderung, Klarheit, Masken, Vergleichsansicht und Export rechnen auf der CPU ([What runs on the GPU](user-guide.md#what-runs-on-the-gpu)).
- **Pinsel reagiert träge:** rund 50 ms von der Mausbewegung bis zum Bild bei 30 Strichen.
- **Weichzeichner mit großem Radius** rechnet auf einem verkleinerten Bild; Abweichung 1–2 %, vor allem am Rand.
- **Rückgängig-Speicher:** Die Punkte eines Strichs sind jetzt geteilt (`StrokePoints`, Arc, Kopie erst beim Schreiben), JSON unverändert. Gemessen: 3000 Striche à 40 Punkte, je einer pro Schritt, 200 Schritte behalten: Punktdaten 186,5 MB (private Kopien) auf 0,96 MB (Faktor 194). Offen: die Strichliste selbst (Kopf je Strich, 48 Byte) wird je Schritt kopiert, rund 70 KB je Schritt bei 1500 Strichen, 14 MB bei 200 Schritten.
- **Statuszeile:** „autosave“ bleibt auch bei langen Meldungen sichtbar; Meldungen werden bei Platzmangel abgeschnitten (headloser Statusleisten-Test).
- **Arbeitsspeicher beim Export:** 1,4 GB je Bild, mit Rauschminderung in voller Größe 3,1 GB; ein Layer-Bild braucht das je Ebene.
- **Weitergabe-Paket:** nicht signiert (Windows warnt beim Start), kein Installer, auf keinem zweiten Rechner gestartet. Das Paketskript ist seit der Umstellung der Paketnamen auf `YYMM.N` nicht gelaufen.

Messwerte (Scan, Bildwahl bis Bild) stehen in [performance.md](performance.md).

## 3. Nicht von Hand geprüft

Automatisch mit künstlichen Eingaben getestet, aber von mir nicht mit echter Maus und Tastatur bedient:

- Alle Dateidialoge, Textfelder im Export-Node
- Verlaufsfenster („Restore this graph“), Konfliktabfrage, Rückfrage bei ungespeicherten Änderungen, Wiederherstellungs-Dialog
- Export-Dialog im Node-Modus, „Run Export nodes…“, Abbrechen, „Retry failed“
- Rezepte umbenennen und löschen, „Use anyway“ beim Neuverknüpfen
- Clean Feed, Vollbild, zweites Fenster, Abziehen eines Monitors
- HDR Merge, Panorama und HDR-Panorama mit echten Reihen
- Seit 29.11.: Node auf einer Verbindung einfügen (Strg+Leertaste), Anfasser über einem gepinnten Node, Panel-Schalter oben rechts, kompakte Regler-Zeilen, Bildknöpfe statt Auswahllisten, „Reset settings“ am Node
- Lauf auf einem anderen Rechner

## 4. Noch nicht gebaut

Reihenfolge nach meinem Vorschlag; Details im [Fahrplan](roadmap.md).

1. **Layer-Modus „All combinations“:** jede Kombination als eigener Galerie-Eintrag „A × B“, Export-Name aus beiden Dateinamen.
2. **Höhere Auflösung beim Zoomen** auch in Split View.
3. **Pinsel, Zuschnitt und Ausrichten in der geteilten Ansicht.**
4. **ACES-Ausgabe und HDR:** SDR erledigt: ACES 2.0 Output Transform (100 nit, Rec.709-limitiert, Port der OpenColorIO-Referenz in `rawgraph-scopes/src/aces2.rs`; Viewer, Scopes und Export nutzen eine gebackene 97³-3D-LUT, Schaper ACEScct 0..1024, Ausgabe sRGB-kodiert; gegen OCIO 2.6 ≤0,15 % Codewert auf dem Referenzsatz; Inverse als 129³-LUT, die die Vorwärts-LUT invertiert, sodass Display-Quellen 1:1 erscheinen). Offen: HDR-Vorschau und -Export in PQ (HDR10), Scopes mit Nits-Skala (Frage 19).
5. **Objektivdatenbank** für Verzeichnung und Vignette (Frage 27); Farbsäume aus dem Bild schätzen; Kameraprofile.
6. **GPU-Rechenweg ausbauen:** Masken, Layer, Rauschminderung, Lens Correction, Geometrie, Scopes; Filter mit Radius-Karte.
7. **Lokale Werkzeuge:** Dunst entfernen, Fleckenentfernung.
8. **Graph-Bedienung:** Kommentare, Ausrichten.
9. **Weitere Nodes:** Körnung; KI-Masken (Motiv, Himmel), importiertes Bild.
10. **Mehrbild-Funktionen:** Fokus-Stapel; HDR-Ausrichtung mit Drehung/Subpixel; Gruppen per Auswahl in der Galerie bilden.
11. **Bibliothek:** Stapel, Analyse-Filter (Helligkeit); Stichwörter in HEIC-Dateien.
12. **Zusammenarbeit:** Zusammenführen gleichzeitiger Änderungen, Sperren, Rechte (Frage 29).
13. **Scopes:** HDR-Skalen, CIE-Farbtafel, Vergleich mit Resolve an Testbildern.
14. **Arbeitsbereiche:** Scopes und Clean Feed auf drittem und viertem Monitor.
15. **Betrieb:** Installer, Signatur, macOS und Linux (HEIC dort ohne Encoder).
16. **Virtuelle Webcam als Ausgabe:** ein Node, der das Ergebnis des Graphen live als virtuelle Kamera bereitstellt (z. B. eine bearbeitete Live Capture für Teams, Zoom, OBS). Zuerst Windows, später macOS und Linux; Details im [Fahrplan](roadmap.md).
