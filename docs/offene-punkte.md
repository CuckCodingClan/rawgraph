# RawGraph – Offene Fragen und bekannte Mängel

Stand: 29.11.2026. Was gebaut ist, steht im [Benutzerhandbuch](user-guide.md) und im [CHANGELOG](../CHANGELOG.md); die Planung in [Anforderungen und Fahrplan](roadmap.md), die Nodes in der [Node-Liste](node_structure.md).

Antworten bitte mit der Nummer. Wo ein Vorschlag steht, reicht „Vorschlag“.

## 1. Offene Fragen

| Nr. | Frage | Mein Vorschlag |
|---|---|---|
| 3 | Darf ich das Programm selbst mit Maus und Tastatur bedienen? Das übernimmt für einige Minuten deinen Bildschirm und braucht deine Freigabe am Rechner. Ohne das bleibt alles Interaktive ungeprüft (siehe Abschnitt 4). | Ja, zu einem Zeitpunkt, den du nennst. |
| 7 | Die Ansicht nutzt eine Näherung der ACES-Wiedergabe. Soll die echte ACES-Ausgabe ACES 1.3 oder 2.0 werden? | ACES 2.0. |
| 17 | Wo soll die Projektdatei liegen? Bisher dort, wo du speicherst. | So lassen. |
| 18 | Welche CPU hat der Hauptrechner (RTX 5090, 128 GB)? | – |
| 19 | Hat einer deiner Monitore HDR, und welches Ziel gilt (PQ oder HLG, wie viele Nits)? Ohne Antwort baue ich kein HDR. | – |
| 21 | macOS und Linux stehen als Pflicht in den Anforderungen. Auf welchem Gerät lässt sich das prüfen, und bis wann? | Sobald ein Mac oder Linux-Rechner mit Rust bereitsteht. |
| 22 | Lizenz: Die RAW-Bibliothek `rawler` steht unter LGPL-2.1 und ist fest in die exe gelinkt. Bei Weitergabe entstehen Pflichten; das Paket beantwortet sie nur mit einem Quelltext-Angebot. Bleiben wir dabei? | Vorerst ja; vor einem Verkauf neu entscheiden. |
| 23 | Die Standard-Helligkeit für RAW ist an deinen zwölf Beispielen gemessen (+1,6 Blenden, dazu der Wert aus der Datei). Canon liegt rund 0,2 Blenden über Sony. Soll es einen Wert je Kamera geben? | Ja, sobald mehr Beispiele je Kamera vorliegen. |
| 27 | Lens Correction „Auto“ nutzt die Korrekturdaten in der Datei; die gibt es nur bei Sony-DNG. Soll eine Objektivdatenbank dazu (Lensfun: Programmteil LGPL-3, Daten CC-BY-SA)? | Ja, als eigene Welle. |
| 28 | Layer-Modus „All“ (jede Kombination): Wie sollen die Ergebnisse heißen und in der Galerie erscheinen? | Jede Kombination als eigener Eintrag „A × B“, Export-Name aus beiden Dateinamen. |
| 29 | Zusammenarbeit: Projektdatei im geteilten Ordner mit Revisionsprüfung (gebaut) oder später ein Datenbank-Server? Die Abwägung steht in [project-format.md](project-format.md). | Vorerst geteilter Ordner; Server erst bei echtem Mehrbenutzer-Bedarf. |

## 2. Entschieden nach Vorschlag

Ohne Widerspruch so umgesetzt; jederzeit änderbar.

| Nr. | Thema | So ist es jetzt |
|---|---|---|
| 2 | UI-Technik | Natives Rust-Fenster (egui). |
| 4 | Baseline-Belichtung | Develop wendet sie automatisch auf RAW an, abschaltbar. |
| 5 | Belichtungswert | +1 macht das Bild eine Blende heller. |
| 6 | Weißabgleich | Absolut in Kelvin und Tönung (höhere Tönung = mehr Magenta, wie Lightroom), relative Verschiebung in Mired. |
| 8 | Ausgebrannte Lichter | Werden neutral gemischt, abschaltbar; keine Rekonstruktion. |
| 9 | Split-Node | Sechs benannte Bereiche plus „Unmatched“. |
| 10 | Bilder ohne Messwert | Beim Filter standardmäßig ausgeschlossen, beim Split-Node „Unmatched“; je Node einstellbar. |
| 11 | Dasselbe Bild über mehrere Eingänge | Erster verbundener Eingang gewinnt. |
| 13 | Rauschminderung | Klassisch, auf ISO 2500 abgestimmt, wahlweise an die ISO gekoppelt. |
| 20 | Scope-Zeitziel auf CPU | Zurückgestellt. |
| 24 | GPU-Rechenweg | Eingebaut, mit automatischem Rückfall auf die CPU. |
| 25 | Export-Farbraum | sRGB, Display P3, Adobe RGB und Rec. 2020 mit eingebettetem Profil. Mit „ACES (approx.)“ bleiben die Farben im sRGB-Umfang; die größeren Farbräume wirken erst mit „Clip“ oder „Soft highlights“ voll. |
| 30 | Merge bei gleichem Dateinamen | Standard „beide behalten“; wählbar „erster“ oder „letzter Eingang gewinnt“. |
| 31 | Layer-Paarung „Match“ | Die Ebene mit den meisten Bildern bestimmt die Sammlung; kürzere Ebenen wiederholen sich. Ebene 1 liegt unten und bestimmt die Bildgröße. |
| 32 | Export bei vorhandener Datei | Standard „Skip“. Zwei gleichnamige Bilder in einem Lauf: „Rename“ nummeriert durch, „Skip“ überspringt das zweite, „Overwrite“ bricht vor dem Schreiben ab. |
| 33 | Export in Quellordner | Wird abgelehnt: In einen Ordner mit Quellfotos schreibt das Programm nie. |
| 35 | Konflikt beim Speichern | Hat jemand anderes inzwischen gespeichert: als Kopie speichern, überschreiben (mit zweiter Rückfrage) oder abbrechen. Zusammengeführt wird nichts. |

## 3. Bekannte Mängel

- **Layer nur im Modus „Match“.** „All combinations“ ist sichtbar, aber ausgegraut (Frage 28).
- **Lens Correction „Auto“** wirkt nur bei Sony-DNG; ob sie genau wie bei Adobe sitzt, ist nicht gegengeprüft.
- **AVIF ist langsam:** 3–5 s je Bild bei Langkante 2048, rund 7,5 s bei 24 Megapixeln. Adobe RGB geht als AVIF nicht. AVIF-Pixel sind nicht durch Zurücklesen geprüft.
- **Exportierte Farbprofile** sind durch Tests belegt, aber in keinem farbverwalteten Betrachter angesehen.
- **Nicht alles läuft auf der GPU:** u. a. Layer, Lens Correction, Rauschminderung, Klarheit, Masken, Vergleichsansicht und Export rechnen auf der CPU ([What runs on the GPU](user-guide.md#what-runs-on-the-gpu)).
- **Zoom vergrößert die Vorschau:** Beim Hineinzoomen wird noch keine höhere Auflösung nachgeladen. Schärfen ist in der Vorschau deshalb kaum sichtbar; die Stärke am Export in Originalauflösung beurteilen.
- **Viewer-Anfasser** (z. B. Verlauf über einem gepinnten Develop) gehen nur im einzelnen Viewer, nicht in der geteilten Ansicht.
- **Pinsel reagiert träge:** rund 50 ms von der Mausbewegung bis zum Bild bei 30 Strichen.
- **Weichzeichner mit großem Radius** rechnet auf einem verkleinerten Bild; Abweichung 1–2 %, vor allem am Rand.
- **Rückgängig-Speicher:** Wird derselbe Knoten in jedem Schritt geändert (z. B. Strich für Strich in einem Draw-Knoten mit Tausenden Strichen), hält jeder Schritt eine Kopie dieses Knotens.
- **Statuszeile:** „autosave“ wird bei langen Meldungen rechts überdeckt.
- **Arbeitsspeicher beim Export:** 1,4 GB je Bild, mit Rauschminderung in voller Größe 3,1 GB; ein Layer-Bild braucht das je Ebene.
- **Vorschaubilder** beachten Farbprofile der Eingabedatei nicht.
- **Weitergabe-Paket:** nicht signiert (Windows warnt beim Start), kein Installer, auf keinem zweiten Rechner gestartet.

Messwerte (Scan, Bildwahl bis Bild) stehen in [performance.md](performance.md).

## 4. Nicht von Hand geprüft

Automatisch mit künstlichen Eingaben getestet, aber nicht mit echter Maus und Tastatur bedient:

- Alle Dateidialoge, Textfelder im Export-Node
- Verlaufsfenster („Restore this graph“), Konfliktabfrage, Rückfrage bei ungespeicherten Änderungen, Wiederherstellungs-Dialog
- Export-Dialog im Node-Modus, „Run Export nodes…“, Abbrechen, „Retry failed“
- Rezepte umbenennen und löschen, „Use anyway“ beim Neuverknüpfen
- Clean Feed, Vollbild, zweites Fenster, Abziehen eines Monitors
- HDR Merge, Panorama und HDR-Panorama mit echten Reihen
- Lauf auf einem anderen Rechner

## 5. Noch nicht gebaut

Reihenfolge nach meinem Vorschlag; Details im [Fahrplan](roadmap.md).

1. **Layer-Modus „All“** und zusammengesetzte Bild-Identitäten (Frage 28).
2. **ACES-Ausgabe und HDR:** echte Output-Transforms, HDR-Vorschau und -Export, Scopes mit Nits-Skala (Fragen 7 und 19).
3. **Volle Auflösung beim Zoomen** im Viewer.
4. **Objektivdatenbank** für Verzeichnung und Vignette (Frage 27); Farbsäume aus dem Bild schätzen; Kameraprofile.
5. **GPU-Rechenweg ausbauen:** Masken, Layer, Rauschminderung, Lens Correction, Geometrie, Scopes; Filter mit Radius-Karte.
6. **Lokale Werkzeuge:** Dunst entfernen, Fleckenentfernung.
7. **Graph-Bedienung:** Kommentare, Ausrichten.
8. **Weitere Nodes:** Körnung; KI-Masken (Motiv, Himmel), importiertes Bild.
9. **Mehrbild-Funktionen:** Fokus-Stapel; HDR-Ausrichtung mit Drehung/Subpixel; Gruppen per Auswahl in der Galerie bilden.
10. **Bibliothek:** Stapel, Analyse-Filter (Helligkeit); Stichwörter in HEIC-Dateien.
11. **Zusammenarbeit:** Zusammenführen gleichzeitiger Änderungen, Sperren, Rechte (Frage 29).
12. **Scopes:** HDR-Skalen, CIE-Farbtafel, Vergleich mit Resolve an Testbildern.
13. **Arbeitsbereiche:** Scopes und Clean Feed auf drittem und viertem Monitor.
14. **Betrieb:** Installer, Signatur, macOS und Linux (HEIC dort ohne Encoder).
