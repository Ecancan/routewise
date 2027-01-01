# Model Evolution v2 — canlı başarı ölçümü ve geri-beslemeli routing

> Historical design note, written for the 0.3 Python service. The modules it names now live in `src/` (see the architecture guide) (for example `proxy.py` → `src/application/proxy.rs`); the offline importer is `routewise import-outcomes`.

Tarih: 2026-12-10 · Baz: `1596ed7` · Durum: **plan (kod değişikliği yok)**

## 1. Mevcut durum (analiz)

### Var olan altyapı (v1)
- `evolution/classifier.py` — TR/EN regex ile kabul / ret / bilinmiyor etiketi.
- `evolution/store.py` — `outcomes` tablosu (ledger sqlite içinde).
- `evolution/metrics.py` — A/(A+R) first-pass oranı, coverage, pencere farkı (delta_pp).
- `evolution/importer.py` — Hermes `state.db` → outcomes, **elle çalıştırılan** offline CLI.
- `GET /api/evolution` + dashboard `EvolutionPage.tsx`.

### Neden hiç değer üretmiyor (ölçülen)
| Bulgu | Kanıt |
|---|---|
| `outcomes` tablosu boş | `SELECT count(*) FROM outcomes` → 0 |
| Importer hiç çalıştırılmamış, otomatik tetikleyici yok | sadece `routewise import-outcomes` |
| Join anahtarı yok: Hermes `X-Routewise-Turn` / `X-Routewise-Session` göndermiyor | `integrations/` içinde header yok; 677 turn_id'nin hepsi proxy'nin ürettiği `uuid4` → Hermes mesaj id'siyle eşleşemez |
| Trafiğin çoğu Mac'ten geliyor, transkriptleri bu sunucuda değil | `client_machine=ahmets-macbook-pro` 1175 satır, `hermesagent` 189; sunucuda `~/.hermes/state.db` yok |
| Tasarım oturum başına yalnızca **ilk cevabı** değerlendiriyor | 116 oturum → en fazla 116 örnek; 41 oturumda ≥2 tamamlanmış tur var, onlar boşa gidiyor |
| Routing tamamen statik benchmark'a dayalı | `pool.rank()`: `quality = matrix.quality[workload]`; kullanıcı geri bildirimi hiçbir terimde yok |
| `failure_signal` sadece anlık yeniden karar tetikliyor, modele kalıcı ceza yazmıyor | `proxy.choose_route()` |

### Metrikleri bozacak veri kalitesi sorunları (önce düzeltilmeli)
- **Inference satırlarının %62'si `error`** (1088 error / 664 complete). `anthropic` ve `claude-code` neredeyse hiç `complete` üretmemiş (claude-code: 9 complete / 207+ error); başarılı cevapların %55'i `free_fallback` (OpenRouter ücretsiz modeller). Yani bugün "hangi model iyi" sorusunun cevabı büyük ölçüde "hangi model **çalışabildi**".
- Hata türü ayrımı yok: kota (429), auth (401/403), transport/timeout, içerik hatası hepsi `status='error'`.
- Model adı tutarsızlığı: `routes.json` → `claude-sonnet-5.5`, ledger → `claude-sonnet-5-5`. Gruplama için normalize edilmeli.
- Latency kolonu yok → "verim" ölçülemiyor.
- `states` (oturum → son karar) sadece bellekte; servis restartında son tur bilgisi kayboluyor.

## 2. Temel tasarım kararı: değerlendirmeyi proxy içinde, canlı yap

Proxy her yeni istekte konuşmanın tamamını görüyor: `[... önceki asistan cevabı, yeni kullanıcı mesajı]`.
`choose_route()` zaten `prior = states[sid]` ile **bir önceki turu hangi modelin cevapladığını** biliyor ve yeni kullanıcı mesajını (`latest`) okuyor. Dolayısıyla:

> Yeni kullanıcı mesajı = bir önceki cevaba verilen tepki. Bunu yerelde sınıflandır, sonucu önceki turun `(provider, model, workload, turn_id)`'sine yaz.

Avantajlar: Hermes'te değişiklik gerekmez, Mac/sunucu/OpenCode tüm istemciler için çalışır, join belirsizliği yok (aynı süreç, aynı `turn_id`), metin hiçbir yere yazılmaz (sadece etiket). Offline importer, isteğe bağlı geçmiş doldurma aracı olarak kalır.

## 3. Ölçülecek metrikler

Birim: **tur** (bir asistan cevabı) ve **görev** (Jev'in `task_relation=new` ile başlattığı, `continuation` ile devam eden tur zinciri).

| Metrik | Tanım | Soru |
|---|---|---|
| Turn acceptance | kabul / (kabul + ret) | Cevabı beğendim mi? |
| **One-shot çözüm oranı** | görevin ilk cevabından sonra hiç ret/düzeltme yok ve açık kabul var (veya görev temiz kapandı) | Tek seferde çözdü mü? |
| Turns-to-resolution | görevin kabul edilene kadar tur sayısı | Kaç denemede çözdü? |
| Rework oranı | ret/düzeltme içeren görevler / tüm görevler | |
| Regenerate oranı | aynı kullanıcı mesajının birebir tekrar gönderilmesi (güçlü negatif sinyal) | |
| Reliability | complete / (complete + transport error) — kota hataları hariç | Model çalışabiliyor mu? |
| Verim | p50/p95 latency, token/kabul edilen cevap, quota_cost/kabul edilen cevap | Bana ne kadar verim veriyor? |
| Coverage | sinyal alınan tur / tüm turlar | Verinin ne kadarı ölçülebiliyor? |

Hepsi `(provider, model_normalized, workload)` kırılımında, 7g/30g pencerede, önceki pencereye göre delta ile.

## 4. Sinyal kaynakları (güven sırasına göre)

1. **Açık geri bildirim (en güvenilir):** Hermes `routewise-status` plugin'ine `/routewise good` / `/routewise bad [not]` komutu → `POST /api/feedback` son turu etiketler. Dashboard Activity sayfasında tur bazında 👍/👎.
2. **Örtük, deterministik (varsayılan):** mevcut classifier'ın genişletilmiş hali (rubric v2): teşekkür/kabul, düzeltme/ret, mevcut `FAILURE_SIGNALS`, birebir tekrar (regenerate), "hayır/değil/yine/hâlâ" kalıpları, kısa süre içinde aynı göreve dönüş. `continuation` + nötr mesaj = sinyal yok (sessizlik kanıt değildir kuralı korunur).
3. **Opsiyonel LLM-judge (varsayılan kapalı):** belirsiz kalan turlar için abonelikteki ucuz bir modele sadece kullanıcı mesajı gönderilip etiket istenir. Gizlilik nedeniyle opt-in.

Açık geri bildirim örtük etiketi her zaman ezer; `source` kolonu saklanır.

## 5. Veri modeli (additive)

```
turn_outcomes(
  turn_id PK, session, task_id, ts, provider, model, model_norm, workload,
  route, reason, label,            -- accepted|rejected|regenerated|unknown|abstain
  source,                          -- implicit_v2|explicit|llm_judge
  reason_code, rubric_version, positive_reasoning, latency_ms, attempt_count
)
task_outcomes(task_id PK, session, first_turn_id, first_model, workload,
  turns, rejections, resolved, one_shot, started_ts, closed_ts)
session_last_turn(session PK, turn_id, task_id, provider, model, workload, ts)  -- restart-safe
```
`events` tablosuna: `latency_ms`, `error_class` (quota|auth|transport|timeout|other). Hiçbir tabloda mesaj metni yok.

## 6. Routing algoritmasına entegrasyon

`pool.rank()` içinde statik `quality` yerine **Bayesçi karışım**:

```
prior      = matrix.quality[workload]            (benchmark)
k          = prior_strength (ör. 8 sanal gözlem)
a, r       = zaman-azalımlı (half-life 14g) kabul / ret sayıları, (model, workload)
observed   = (a + prior*k) / (a + r + k)         -- Beta posterior ortalaması
quality_eff= observed
reliability_pen = rel_alpha * (1 - reliability)  (transport hataları, kota hariç)
latency_pen     = lat_alpha * norm(p50_latency)  (opsiyonel, küçük)
score = quality_eff - cost - share - limit - recency - imputed - reliability_pen - latency_pen
```
- Az veride benchmark baskın, veri arttıkça gerçek deneyim baskın olur (k üzerinden otomatik).
- **Güvenlik sınırları:** `|quality_eff - prior| ≤ max_adjust` (ör. 0.15); `min_sample` altında düzeltme yok; keşif tabanı (ör. %5 Thompson sampling) ki kötü başlayan model sonsuza dek aç kalmasın.
- **Görev içi kaçış:** bir turda ret gelirse aynı görevin bir sonraki turunda reddedilen model shortlist'ten çıkarılır / bir üst kalite basamağına geçilir (bugünkü `failure_signal` yeniden kararını kalıcı kılmak).
- Jev'e giden shortlist açıklamasına (`describe()`) "senin geçmişinde bu workload'da kabul oranı %X (n=Y)" eklenir.
- Config: `pool.feedback = {enabled, mode: shadow|active, prior_strength, half_life_days, max_adjust, min_sample, explore}`.

## 7. Aşamalar

| Faz | İçerik | Çıktı / kabul kriteri |
|---|---|---|
| **P0 Veri hijyeni** | model adı normalize, `error_class`, `latency_ms`, `session_last_turn` kalıcılığı; anthropic/claude-code hata oranının kök nedenini ayrıca incele | Ledger'da hata sınıfları ayrışmış; restart sonrası tur bağlantısı korunuyor |
| **P1 Canlı tur değerlendirme** | `choose_route()` içinde önceki tura tepki sınıflandırma, classifier rubric v2 (tur bazlı, regenerate), `turn_outcomes`/`task_outcomes` yazımı; routing'e dokunmaz | Testler: TR/EN gold set, regenerate, tool-continuation (sinyal yok), restart, failover (sadece complete olan model etiketlenir), metin saklanmıyor |
| **P2 Açık geri bildirim** | `POST /api/feedback`, Hermes `/routewise good|bad`, dashboard 👍/👎 | Explicit etiket implicit'i eziyor |
| **P3 Metrik + dashboard** | `/api/evolution` v2: tablo §3; EvolutionPage: model leaderboard (workload filtresi), one-shot oranı, turns-to-resolution, verim kolonları, trend, güven aralığı (Wilson) | Küçük örneklemde "yetersiz veri" gösterimi |
| **P4 Shadow routing** | `feedback.mode=shadow`: skor hesaplanır, loglanır, dashboard'da "feedback olsaydı seçilecek model" ve fark oranı; seçim değişmez | 1–2 hafta veri, farkların makul olduğu görülür |
| **P5 Aktif routing** | `mode=active`, sınırlar ve keşif tabanıyla; görev içi kaçış | Önceki/sonraki pencerede one-shot oranı ve rework karşılaştırması |
| P6 (opsiyonel) | Offline importer ile geçmiş doldurma; LLM-judge opt-in | |

Öneri: P0+P1 birlikte tek PR (ölçüm başlasın, routing değişmesin), P2+P3 ikinci PR, P4/P5 veri biriktikten sonra.

## 8. Karar gerektiren noktalar
1. v1 planı "routing'i değiştirme, salt okunur analitik" diyordu; P4/P5 bu kuralı bilinçli olarak kaldırıyor — onay gerekli.
2. Örtük sınıflandırma sadece yerel regex mi kalsın, yoksa belirsiz turlar için LLM-judge (abonelik modeli, opt-in) açılsın mı?
3. Açık geri bildirim için tercih edilen yüzey: Hermes komutu, dashboard, ikisi de?
4. `max_adjust` ve `prior_strength` başlangıç değerleri (öneri 0.15 / 8).
5. Anthropic/claude-code hata oranı (neredeyse %100) ayrı bir hata olarak incelensin mi? Bu düzelmeden bu modeller için kalite verisi birikmez.
