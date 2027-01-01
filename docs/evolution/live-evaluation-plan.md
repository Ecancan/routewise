# Model Evolution v2 — canlı değerlendirme ve outcome-aware routing planı

> Historical design note, written for the 0.3 Python service. The modules it names now live in `src/` (see the architecture guide) (for example `proxy.py` → `src/application/proxy.rs`); the offline importer is `routewise import-outcomes`.

Tarih: 2026-12-10 · Durum: öneri (kod değişikliği yok)

## 1. Bugünkü durum (analiz)

**Altyapı var ama hiç veri akmıyor.**

| Parça | Durum |
|---|---|
| `evolution/classifier.py` (TR/EN kabul/ret kuralları) | var, test edilmiş |
| `evolution/importer.py` (Hermes `state.db` → `outcomes`) | var, **hiç çalıştırılmamış** |
| `outcomes` tablosu | var, **0 satır** |
| `/api/evolution` + `EvolutionPage.tsx` | var, boş görünür |
| Routing'e etkisi | **yok** (v1 bilinçli olarak read-only) |

Neden boş:
1. **Importer'ın girdisi bu makinede yok.** Importer, Hermes'in `state.db`'sini okuyup `platform_message_id == X-Routewise-Turn` eşleşmesiyle ledger'a bağlanıyor. Bu sunucuda Hermes kurulu değil (`~/.hermes` yok); istemciler başka makinelerden geliyor (`ahmets-macbook-pro`, `hermesagent`).
2. **Hermes `X-Routewise-Turn` göndermiyor.** Ledger'daki 2148 satırın hepsinin `turn_id`'si proxy'nin ürettiği `uuid4` → hiçbir transcript ile eşleşemez.
3. **Birim yanlış.** `turn_id` = tek bir HTTP çağrısı. Ajan tarzı bir Hermes turu (tool döngüleri) onlarca HTTP çağrısıdır. "Tek seferde çözdü mü?" sorusunun birimi **kullanıcı hedefi (goal)** olmalı: bir kullanıcı mesajı + bir sonraki kullanıcı mesajına kadar olan tüm çağrılar.
4. Pencere `[son 7 tam UTC gün]` → bugünün verisi hiç görünmez; ledger şu an ~22 saatlik.

Ledger'dan gözlemler (son ~22 saat, 116 oturum, ~396 Jev kararı ≈ yeni kullanıcı mesajı):
- 1088 `error` vs 664 `complete` inference. Anthropic / Codex / claude-code çağrılarının neredeyse tamamı hata (quota_exhausted_failover). Gerçekte cevap verenler: `nemotron-3.5-super-vl:free` (231), `kimi-k3.1-pro` (161), `scaledown/toolcall:free` (124), `mimo-v2.6-pro` (94).
- Yani bugün "hangi model iyi" sorusundan önce "hangi model gerçekten cevap verebiliyor" sorusu baskın. Değerlendirme bu iki boyutu ayırmalı (erişilebilirlik ≠ kalite).
- Proxy zaten `is_failure_signal()` ile "olmadı / çalışmıyor" gibi mesajları yakalayıp modeli yeniden seçiyor — ama bunu **kaydetmiyor** ve önceki modele "ceza" olarak yazmıyor. Bu, en ucuz kazanım.

## 2. Temel tasarım kararı: değerlendirmeyi proxy'de canlı yap

Proxy her istekte tüm `messages` dizisini görüyor. Bir oturumda **yeni bir kullanıcı mesajı** geldiğinde, bu mesaj bir önceki hedefe verilen cevabın geri bildirimidir. Önceki hedefi hangi modelin cevapladığını proxy zaten `states[sid]["decision"]`'da tutuyor.

→ Hermes'e, transcript DB'sine, header'a veya importer'a **gerek yok**. Tüm istemcilerde (Hermes, OpenCode, python-openai) çalışır. Mesaj metni hiçbir yere yazılmaz; sadece etiket + sebep kodu saklanır (v1 gizlilik kuralı korunur).

Importer, ileride manuel etiketli doğrulama için opsiyonel kalır.

## 3. Ölçülecek metrikler

### 3.1 Goal (hedef) kaydı
Yeni tablo `goals` (aynı sqlite, additive):

```
goal_id TEXT PK          -- proxy üretir, aynı hedefin tüm HTTP çağrılarına ledger.goal_id olarak yazılır
session TEXT             -- mevcut opak sid
started_at, ended_at INTEGER
workload, difficulty TEXT
final_provider, final_model TEXT   -- son 'complete' inference'ı üreten model (failover sonrası gerçek cevaplayan)
first_provider, first_model TEXT   -- ilk seçilen model (failover analizi için)
calls INTEGER, failovers INTEGER, errors INTEGER
input_tokens, output_tokens INTEGER, cost_usd REAL, latency_ms INTEGER
followup_count INTEGER   -- aynı görev için kaç düzeltme turu gerekti
label TEXT               -- accepted | rejected_rework | implicit_ok | abandoned | unknown
signal_source TEXT       -- explicit | jev_task_relation | failure_signal | timeout
reason_code, rubric_version TEXT
```

### 3.2 Etiketleme kuralı (hedef kapanırken)
Sonraki kullanıcı mesajı geldiğinde önceki hedef kapanır:

| Sinyal | Etiket | Ağırlık |
|---|---|---|
| `classifier` → `rejected_rework` veya `is_failure_signal()` | `rejected_rework` | R = 1 |
| `classifier` → `accepted` ("teşekkürler", "çalıştı", "tam istediğim") | `accepted` | A = 1 |
| Jev `task_relation = new` (conf ≥ 0.8), ret sinyali yok | `implicit_ok` | A = 0.5 (zayıf kabul) |
| Jev `continuation` + nötr mesaj ("devam", ek istek) | `unknown` | sayılmaz |
| Oturumda 30 dk+ yeni mesaj yok | `abandoned` → `unknown` | sayılmaz |
| Hedef hiç `complete` üretemedi | `failed_delivery` | ayrı "reliability" metriği |

Not: v1 rubriği "konu değişikliği hiçbir şey kanıtlamaz" diyordu. Bu doğru, o yüzden `implicit_ok` ayrı tutulur ve yarım ağırlıkla sayılır; dashboard'da açık/örtük ayrımı gösterilir, istenirse ağırlık 0 yapılabilir (`evolution.implicit_weight`).

**Tek seferde çözme (first-pass)**: aynı görev zinciri (Jev `continuation`) içinde ilk cevaptan sonra hiç ret gelmeden `accepted`/`implicit_ok` ile kapanan hedef. `followup_count` = zincirdeki ret sayısı.

### 3.3 Model başına skorlar (provider, model, workload[, difficulty])
- **first_pass_rate** = A / (A + R) — Bayesian düzeltilmiş: `(A + a0) / (A + R + a0 + b0)`, prior benchmark kalitesinden.
- **reliability** = complete'e ulaşan hedef / denenen hedef (quota/auth hatalarından ayrı: gerçek model hataları).
- **turns_to_resolution** ortalaması (1 = tek seferde).
- **verim (efficiency)** = maliyet-ağırlıklı: `accepted_goals / (quota_cost·tokens)` ve `$ / kabul edilen hedef`; abonelik modellerinde quota_cost proxy.
- **latency p50/p90** hedef başına.
- **coverage** ve **güven aralığı** (Wilson %90); `min_sample` altında sıralama yok.

## 4. Routing algoritmasına entegrasyon

Mevcut `pool.rank()`:
```
score = quality[workload] - cost - share - limit - recency - imputed
```
`quality[workload]` şu an sadece dış benchmark yüzdeliği. Öneri:

```
observed  = posterior_mean(A, R | prior = quality[workload], strength = k)   # k ≈ 10 sanal gözlem
quality'  = observed                                   (n = A+R; n küçükse ≈ benchmark)
score     = quality' - cost - share - limit - recency - imputed
            - reliability_penalty(model)               # yeni: gerçek hata oranı
            + explore_bonus(model, workload)           # yeni: UCB / Thompson, küçük
```

- **Shrinkage**: az veride benchmark, çok veride kişisel sonuç baskın → "benim için iyi olan model" öne çıkar.
- **Keşif**: Thompson sampling (Beta(A+a0, R+b0)'dan örnek) veya `c·sqrt(ln N / n)` bonusu, üst sınırlı (`explore_max = 0.05`), sadece `simple/moderate` zorlukta.
- **Failure-signal geri beslemesi**: kullanıcı "olmadı" dediğinde aynı (model, workload) için kısa süreli ceza (ör. 2 saat −0.1) — mevcut `failure_redecision`'ı kalıcı hale getirir.
- **Jev shortlist açıklamasına** gerçek sonuç eklenir: `"senin first-pass oranın 82% (n=34)"` → Jev de kişisel veriyi görür.
- **Güvenlik**: `routes.json → evolution: {routing_mode: "off" | "shadow" | "on", prior_strength, implicit_weight, explore_max, min_sample}`. Varsayılan `shadow`: skor hesaplanır, ledger'a `shadow_pick` yazılır, seçim değişmez. Dashboard'da "shadow vs gerçek seçim" karşılaştırması gösterilir; yeterli veri sonrası `on`.

## 5. Uygulama adımları

| # | İş | Dosyalar | Çıktı |
|---|---|---|---|
| 0 | Pencere düzeltmesi: varsayılan "son 24 saat / son 7 gün kayan pencere" seçeneği, bugünün verisi görünsün | `management.py`, `EvolutionPage.tsx` | dashboard boş kalmaz |
| 1 | `goal_id` üretimi: yeni kullanıcı mesajında yeni id, tool-continuation'da aynı id; `ledger.goal_id` kolonu | `proxy.py`, `ledger.py` | çağrılar hedeflere bağlanır |
| 2 | `goals` tablosu + hedef kapanış (sonraki kullanıcı mesajı / timeout sweeper) | `evolution/goals.py` (yeni), `proxy.py` | canlı veri |
| 3 | Canlı etiketleyici: `classifier.classify_first_answer([latest])` + `is_failure_signal` + Jev `task_relation` birleştirme; rubric v2 | `classifier.py`, `goals.py` | A/R/implicit etiketleri |
| 4 | Geriye dönük backfill: mevcut ledger'dan oturum/decision sırası ile hedefleri yeniden kur (sadece reliability/verim; kabul etiketi yok çünkü metin saklanmadı) | `evolution/backfill.py` | geçmiş verimlilik metrikleri |
| 5 | Metrikler v2: posterior, Wilson CI, reliability, turns_to_resolution, cost/kabul | `metrics.py`, `/api/evolution` | API |
| 6 | Dashboard: model tablosu (first-pass, güven aralığı, tek-seferde %, verim, reliability), açık/örtük ayrımı, shadow karşılaştırması | `EvolutionPage.tsx`, `types.ts` | UI |
| 7 | `pool.rank()`'a `outcome_prior` girişi (saf fonksiyon, proxy I/O'yu sağlar) + shadow modu | `pool.py`, `proxy.py` | shadow routing |
| 8 | 1–2 hafta shadow → eşik sağlanınca `on`; A/B: %10 trafik keşif | config | canlı outcome-aware routing |

Testler her adımda: sentetik TR/EN diyaloglar, failover zinciri (ilk model hata → ikinci cevaplar → kredi ikinciye), tool döngüsü (tek hedef), timeout, `routing_mode=off` iken seçimin birebir değişmediği regresyon testi, mesaj metninin DB'ye yazılmadığı testi.

## 6. Açık kararlar (kullanıcıdan)
1. `implicit_ok` (konu değiştirme) kabul sayılsın mı? Önerim: 0.5 ağırlık, dashboard'da ayrı.
2. Kalite mi verim mi? Skorda kalite/maliyet dengesi — zorluk bazlı mevcut `cost_weight` yeterli mi, yoksa "en ucuz kabul edilebilir model" hedefi mi?
3. Hermes tarafına ayrıca 👍/👎 komutu (`/routewise good|bad`) eklensin mi? Açık sinyal kapsamını ciddi artırır; mevcut `routewise-status` plugin'ine eklenebilir.
4. Anthropic/Codex quota hatalarının bu kadar baskın olması ayrı bir sorun; değerlendirme bunları "kalite" değil "erişilebilirlik" olarak sayacak.
