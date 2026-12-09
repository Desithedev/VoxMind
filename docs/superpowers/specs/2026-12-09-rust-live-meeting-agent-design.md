# Tài liệu Thiết kế Kiến trúc: Rust Live Meeting Agent (Phiên bản v1)

**Ngày lập:** 2026-12-09  
**Trạng thái:** Sẵn sàng để người dùng duyệt (Đã qua Builder Check & cập nhật theo quyết định 1b, 2a, 3a)  
**Kiến trúc đã chọn:** Phương án A (Tauri v2 + Pure Rust Core + React/TypeScript/Zustand)  
**Nền tảng mục tiêu v1:** Windows 10/11 x64 (MSVC), chuẩn bị sẵn lớp trừu tượng cho macOS/Linux ở v2  

---

## 1. Tổng quan, Mục đích & Lý do (Intent & Why)

### 1.1. Bối cảnh và Bài toán
Phần lớn công cụ họp AI hiện nay hoạt động thụ động (chờ cuộc gọi kết thúc mới chép lời và tóm tắt) hoặc phải đưa một "bot ảo" vào phòng họp gây phản cảm cho đối tác. Trong khi đó, nhân viên bán hàng, hỗ trợ kỹ thuật, tư vấn giải pháp và quản lý dự án cần **vòng lặp tương tác trực tiếp với AI agent ngay trong lúc cuộc gọi đang diễn ra (Live Agent Loop)** xuyên suốt 3 pha:
- **Trước cuộc gọi (Pre-call):** Kiểm tra âm thanh 2 kênh độc lập, nạp ngữ cảnh cuộc họp, chủ động kéo tài liệu/dữ liệu khách hàng từ các công cụ nội bộ qua MCP.
- **Trong cuộc gọi (Live):** Thu âm cục bộ tách biệt hoàn toàn kênh **Bạn** (Microphone) và **Họ** (System Audio), phiên âm thời gian thực độ trễ thấp (Local STT 100% MIT hoặc Cloud WebSocket STT tùy chọn), theo dõi số liệu giao tiếp tức thì, đưa ra gợi ý huấn luyện trực tiếp có đối chiếu dữ liệu MCP vừa tra cứu, và để tác nhân MCP tự động phát hiện nhu cầu thông tin hoặc phục vụ lệnh **Hỏi AI ngay**.
- **Sau cuộc gọi (Post-call):** Sinh bản tóm tắt 3 phần chuẩn hóa (Tổng quan tường thuật, Các điểm chính, Các mục hành động), đẩy dữ liệu sang nền tảng tự động hóa (n8n, Zapier, CRM) qua webhook tin cậy, và xuất tệp Markdown đầy đủ bản ghi kèm thông tin chi tiết.

### 1.2. Lý do chọn Kiến trúc Rust-First (Tauri v2)
Lấy cảm hứng nghiệp vụ từ dự án `call.md` nhưng tái kiến trúc toàn bộ tầng lõi sang **Rust + Tauri v2** nhằm giải quyết 4 vấn đề thực tế:
1. **Hiệu năng và độ trễ thời gian thực:** Thu âm WASAPI 2 kênh, khử vọng âm (AEC), lọc giọng nói (VAD) và chạy suy luận Local STT trên CPU đạt độ trễ thấp mà không có hiện tượng dừng Garbage Collection như Node.js/Electron.
2. **Bảo mật Local-first & Tuân thủ bản quyền thương mại:** Cấu hình Local STT mặc định sử dụng mô hình **100% giấy phép MIT** (`moonshine-streaming-tiny-vi` cho tiếng Việt, họ Whisper cho tiếng Anh/song ngữ) để sẵn sàng sử dụng hoặc phân phối thương mại ngay, đồng thời vẫn mở tùy chọn Cloud WebSocket STT nhận trực tiếp luồng PCM 16 kHz qua mạng khi cần độ chính xác tối đa.
3. **Tách kênh tuyệt đối ngay từ phần cứng:** Giữ 2 luồng `You` (Mic) và `Them` (System Audio) tách biệt trước và sau khử vọng âm giúp xác định người nói chính xác 100% và đo đếm ngắt lời không cần thuật toán diarization nặng.
4. **Dấu chân bộ nhớ gọn:** Gói Tauri v2 + WebView2 dùng ít RAM hơn Electron nhiều lần, để dành bộ nhớ cho mô hình STT cục bộ và LLM/Ollama (nếu chạy local).

---

## 2. Mục tiêu, Phi mục tiêu & Chống mục tiêu (Goals, Non-Goals, Anti-Goals)

### 2.1. Mục tiêu (Goals - Phạm vi v1)
1. **Thu âm hai kênh cục bộ & DSP trên Windows:**
   - Thu song song Microphone (`You`) và System Audio Loopback (`Them`) qua WASAPI.
   - Chèn frame im lặng đồng bộ đồng hồ đơn điệu (monotonic clock) khi loopback không phát callback.
   - Khử vọng âm (`sonora-aec3`) lấy kênh `Them` làm tham chiếu để triệt tiếng loa lọt vào Mic, kèm lọc nhiễu/cân bằng âm lượng và resample về 16 kHz Mono `f32`.
   - Tùy chọn ghi âm cục bộ ra đĩa (stereo `L=You, R=Them`).
2. **Kiến trúc Phiên âm Hợp nhất (`TranscriptionProvider`):**
   - **Chế độ Local STT (mặc định offline, 100% MIT):**
     - *Tiếng Việt mặc định (100% MIT):* Chạy **`moonshine-ai/moonshine-streaming-tiny-vi`** (MIT, ~34M tham số) qua trait nội bộ `LocalAsrBackend` (tích hợp Silero VAD) cho bản nháp streaming độ trễ thấp (~500-800ms trên CPU), tùy chọn ghép **Pass 2 chốt câu / song ngữ** bằng **Whisper ONNX (`whisper-large-v3-turbo-int8` hoặc `whisper-small`, MIT)**.
     - *Tiếng Anh mặc định (MIT):* Silero VAD + Whisper ONNX (`whisper-small.en` hoặc `distil-whisper-small.en`), có compile feature flag tùy chọn `whisper-gpu` dùng `whisper-rs` cho máy có GPU rời.
     - *Tùy chọn Opt-In Cá nhân / Phi thương mại (tắt mặc định):* Cho phép người dùng tự bật và tải trực tiếp từ Hugging Face sau khi xác nhận cảnh báo bản quyền trong Model Manager đối với `hynt/Zipformer-30M-RNNT-Streaming-6000h` (`CC-BY-NC-ND-4.0`) và `moonshine-ai/moonshine-base-vi` (`Moonshine Community License`, miễn phí dưới \$1M doanh thu/năm). Ứng dụng tuyệt đối không đóng gói hay phân phối lại các checkpoint này.
   - **Chế độ Cloud WebSocket STT (`CloudWsSttProvider`):** Nhận trực tiếp raw PCM 16 kHz từ `audio-capture` qua WebSocket mở (ưu tiên **Deepgram Nova Streaming**, thiết kế sẵn adapter mở cho **Speechmatics** và **OpenAI Realtime Transcription**), kèm cơ chế **Auto-Fallback** sang `LocalSttProvider` nếu WebSocket gián đoạn quá 5 giây.
3. **Thông tin tình báo trực tiếp (Live Intelligence):**
   - **Metrics Engine (0ms, không tốn token LLM):** Tỷ lệ nói Bạn/Họ, tốc độ nói (WPM), cảnh báo độc thoại (monologue), đếm ngắt lời/nói chồng (overlap).
   - **Stateful Live Agent Orchestrator (Hybrid LLM + MCP):**
     - Hybrid LLM Client hỗ trợ chuẩn OpenAI-compatible HTTP streaming (OpenAI, Gemini OpenAI endpoint, OpenRouter, Ollama, LM Studio) và adapter Anthropic Messages API; tách 2 profile `fast_profile` (Live) và `strong_profile` (Post-call).
     - **MCP Host (`rmcp`):** Kết nối đồng thời nhiều MCP Server qua `stdio` (local) và `Streamable HTTP/SSE` (remote), tự động phát hiện nhu cầu tra cứu qua pipeline 2 tầng chống spam, chỉ tự thực thi tool `read_only` và yêu cầu duyệt 1 chạm với tool có tác động ghi/gửi dữ liệu.
     - **Gắn kết MCP vào Live Coaching & `Hỏi AI ngay`:** Mọi kết quả MCP hoàn tất trong phiên họp được nạp trực tiếp vào bộ nhớ ngữ cảnh `McpContextStore` để thẻ Live Coaching tổng hợp dữ liệu thực tế từ CRM/Notion/GitHub; đồng thời nút **`Hỏi AI ngay`** được phép gọi tool MCP (có tạm dừng chờ duyệt 1 chạm nếu gặp tool `RequireApproval`).
4. **Xử lý sau cuộc gọi (Post-Call Pipeline):**
   - Tóm tắt 3 phần có cấu trúc JSON chặt chẽ: (1) Tổng quan tường thuật, (2) Các điểm chính, (3) Các mục hành động.
   - Gửi dữ liệu cuộc họp qua Webhook (n8n, Zapier, CRM) có chữ ký HMAC-SHA256 và hàng đợi `webhook_outbox` trong SQLite có retry backoff.
   - Xuất Markdown (`.md`) gồm YAML frontmatter, 3 phần tóm tắt, thông tin MCP đã tra cứu, số liệu và toàn bộ bản ghi 2 kênh có timestamp.
5. **Ứng dụng Desktop & Kỷ luật mã nguồn:**
   - Giao diện React + TypeScript + Zustand giao tiếp type-safe qua `tauri-specta`.
   - Áp dụng bộ 265 quy tắc từ `leonardomso/rust-skills` ngay từ bước khởi tạo workspace.

### 2.2. Phi mục tiêu (Non-Goals - Chưa làm ở v1)
- Không phát triển bot tự tham gia link họp Zoom/Google Meet/Teams.
- **VideoDB SDK 0.3.0, quay màn hình và visual indexing được chuyển sang lộ trình v2:** Do `@videodb/recorder` 0.3.0 bọc binary thu âm riêng mở trực tiếp thiết bị OS (xung đột với chuỗi `sonora-aec3`, `MetricsEngine` và `Auto-Fallback` thuần Rust trên `audio-capture`), v1 bỏ VideoDB để giữ kiến trúc Rust thuần nhất quán và dùng Cloud WebSocket STT mở qua raw PCM 16 kHz.
- Không xây dựng máy chủ đồng bộ đám mây nhiều người dùng hoặc tính năng phân quyền đội nhóm (ứng dụng phục vụ cá nhân chạy cục bộ).
- Chưa phát hành bộ cài hoàn chỉnh cho macOS và Linux ở v1 (nhưng thiết kế sẵn trait `AudioCaptureBackend` để mở rộng sau mà không sửa DSP/STT/Agent).
- Không đóng gói cứng file trọng số mô hình vào file cài đặt `.msi`/`.exe`; cung cấp Model Manager tải theo nhu cầu có kiểm tra SHA-256.

### 2.3. Chống mục tiêu (Anti-Goals - Những điều tuyệt đối tránh)
- **Không để tiếng loa lặp đôi trên 2 kênh:** Nếu người dùng bật loa ngoài, không để lời của "Họ" bị ghi nhận lại ở kênh "Bạn" làm sai lệch toàn bộ metrics, MCP trigger và tóm tắt.
- **Không gây nhiễu nhân viên bằng spam AI/MCP hoặc vòng lặp tool vô hạn:** Tuyệt đối không bắn gợi ý liên tục mỗi vài giây, không gọi trùng một tool MCP cho cùng truy vấn, và luôn chặn trần số bước gọi tool liên tiếp trong `Hỏi AI ngay`.
- **Không nghẽn audio callback hoặc rò rỉ bộ nhớ:** Không cấp phát heap, không `Mutex` trong luồng callback âm thanh; không dùng unbounded channel khiến RAM tăng mất kiểm soát trong cuộc họp dài 2-3 giờ.
- **Không mất dữ liệu cuộc họp khi sập app/mất mạng:** Mọi bản ghi `is_final`, thẻ thông tin và kết quả MCP phải ghi gia tăng xuống SQLite ngay khi phát sinh.
- **Không vi phạm bản quyền khi phân phối thương mại:** Pipeline mặc định v1 phải 100% giấy phép mở tương thích thương mại (MIT); mọi mô hình non-commercial (`CC-BY-NC-ND-4.0`) hay có ngưỡng doanh thu (`Moonshine Community License`) chỉ là tùy chọn Opt-In do người dùng tự tải về sử dụng cá nhân.

---

## 3. Ràng buộc kỹ thuật & Môi trường (Constraints)

1. **Môi trường phát triển & Build trên Windows:**
   - Hệ điều hành mục tiêu v1: Windows 10/11 x64 với Visual Studio MSVC (đã kiểm chứng trên máy đích: `rustc 1.99.1`, `cargo 1.99.1`, `node v26.7.0`, `pnpm 12.3.4`, `git 2.55`), WebView2 Runtime.
   - **Ràng buộc liên kết `sherpa-onnx` trên Windows MSVC:** Crate `sherpa-onnx` (2.x) khi dùng static linking mặc định biên dịch với CRT `/MT`, dễ xung đột với các crate Windows/Tauri dùng `/MD`. Do đó bắt buộc cấu hình:
     ```toml
     sherpa-onnx = { version = "2.0.3", default-features = false, features = ["shared"] }
     ```
     để dùng thư viện liên kết động và tự động copy `.dll` cạnh binary đích, đồng thời hỗ trợ biến môi trường `SHERPA_ONNX_LIB_DIR` cho môi trường build offline.
   - **Ưu tiên pure Rust cho DSP:** Sử dụng `sonora-aec3`, `rubato`, `rtrb` (pure Rust, không cần biên dịch CMake/C++ WebRTC) để giữ quy trình build Windows MSVC đơn giản và ổn định.
2. **Ngân sách tài nguyên máy đích:**
   - Phải chạy ổn định trên laptop CPU-only RAM 16 GB (và vận hành được ở chế độ 1-Pass `MitMoonshineStreaming` trên máy 8 GB RAM).
   - Hai kênh `You` và `Them` chỉ nạp **01 thực thể model** (`Recognizer` / `Session`) vào RAM và cấp 2 `Stream` / state riêng biệt để tiết kiệm 50% bộ nhớ.
3. **Kỷ luật lập trình Rust (`leonardomso/rust-skills`):**
   - Cài đặt bộ quy tắc `leonardomso/rust-skills` vào thư mục workspace trước khi viết code Phase 1.
   - Bật Cargo workspace lints nghiêm ngặt: cấm `.unwrap()` / `.expect()` ở mọi crate thư viện và luồng runtime (`clippy::unwrap_used = "deny"`), lỗi thư viện định nghĩa bằng `thiserror`, tầng ứng dụng tổng hợp bằng `anyhow` hoặc typed AppError trả qua `tauri-specta`.
   - Mọi kênh bất đồng bộ đều là `bounded` channel (`tokio::sync::mpsc::channel`) với chính sách backpressure rõ ràng; tuyệt đối không giữ `std::sync::MutexGuard` qua điểm `.await`; cô lập mọi khối `unsafe` (nếu có ở FFI/WASAPI/C-API) trong các wrapper RAII an toàn.
4. **An toàn bí mật & Dữ liệu cục bộ:**
   - Toàn bộ API key (LLM, Cloud STT), Bearer token của MCP remote và Webhook HMAC secret lưu trong **Windows Credential Manager** thông qua crate `keyring`.
   - CSDL SQLite chỉ lưu `secret_ref` (tên tham chiếu), không lưu mật khẩu/token dạng văn bản thuần.

---

## 4. Các phương án kiến trúc đã cân nhắc (Approaches)

| Tiêu chí | Phương án A (Đã chọn): Tauri v2 + Pure Rust Core | Phương án B: Electron + Hono/tRPC 11/Drizzle + Rust Sidecar | Phương án C: Tauri v2 + Node/Bun Sidecar |
| :--- | :--- | :--- | :--- |
| **Stack Backend** | Rust thuần (`tokio`, `tauri-specta`, `sqlx`, `rmcp`) | Node.js/TypeScript (`Hono`, `tRPC 11`, `Drizzle`) + Rust sidecar | Rust shell + Node sidecar (`Hono`, `tRPC 11`, `Drizzle`) |
| **Thu âm & Local STT** | Trực tiếp in-process bằng Rust (`wasapi`, `sonora-aec3`, `sherpa-onnx` / `ort`) | Qua tiến trình Rust sidecar giao tiếp Local WS | Qua Rust hoặc sidecar |
| **An toàn kiểu End-to-End** | `tauri-specta` sinh tự động `bindings.ts` (tương đương tRPC) | `tRPC 11` trên HTTP `Hono` | `tRPC 11` trên Local HTTP |
| **Cloud STT** | `CloudWsSttProvider` mở qua WebSocket raw PCM 16 kHz (Deepgram/Speechmatics/OpenAI Realtime); dời VideoDB sang v2 | Dùng `@videodb/recorder` 0.3.0 sidecar/in-process | Dùng `@videodb/recorder` 0.3.0 Node |
| **RAM/Kích thước/Độ phức tạp** | Nhẹ nhất, 1 runtime lõi duy nhất, không cần đóng gói sidecar Node | Nặng (Chromium + Node + Rust), 2 runtime cần đồng bộ build | Trung bình, 2 runtime backend chồng chéo |

**Kết luận chọn Phương án A** vì ưu tiên hàng đầu của dự án là khai thác tối đa sức mạnh Rust cho chuỗi thu âm 2 kênh thời gian thực, suy luận STT tiếng Việt/Anh cục bộ và bảo mật dữ liệu tại máy.

### Bảng ánh xạ từ Stack tham chiếu ban đầu sang Phương án A

| Thành phần đề xuất ban đầu | Vai trò tương đương trong Phương án A | Lý do chuyển đổi |
| :--- | :--- | :--- |
| **tRPC 11** + **Hono** | **`tauri-specta`** (+ **`axum`** nếu cần HTTP/WS cục bộ mở rộng) | `tauri-specta` tự sinh hàm gọi và event TypeScript an toàn kiểu trực tiếp từ hàm `#[tauri::command]` của Rust, không cần chạy thêm HTTP server nội bộ giữa Main và Renderer. |
| **Drizzle ORM + SQLite** | **`sqlx`** (SQLite + WAL + FTS5) | Kiểm tra câu truy vấn SQL lúc biên dịch (`compile-time checked`), hỗ trợ migration chuẩn, hiệu năng native và tích hợp FTS5 tìm kiếm bản ghi tức thì. |
| **MCP SDK** | **`rmcp`** (Official Rust MCP SDK) | Hỗ trợ chuẩn `stdio` (`TokioChildProcess`) và `StreamableHttpClientTransport`, đồng nhất hoàn toàn trên Tokio runtime. |
| **Zustand** | **Zustand** (giữ nguyên) | Chạy tại React frontend trong WebView2, kết hợp trực tiếp với `bindings.ts` của `tauri-specta`. |
| **VideoDB SDK (0.3.0)** | **`CloudWsSttProvider`** (Deepgram / Speechmatics / OpenAI Realtime); **VideoDB dời sang v2** | `@videodb/recorder` 0.3.0 dùng binary mở thẳng mic/system OS nên xung đột với `audio-capture` và `sonora-aec3`. Thay bằng WebSocket STT nhận raw PCM 16 kHz giúp Cloud và Local dùng chung 1 đường audio sạch. |
| **`leonardomso/rust-skills`** | **Bộ quy tắc AI Agent** trong repo | Hướng dẫn AI coding agent viết code Rust chuẩn mực xuyên suốt quá trình phát triển. |

---

## 5. Thiết kế kiến trúc chi tiết (System Design)

### 5.1. Sơ đồ tổng thể hệ thống

```text
+-----------------------------------------------------------------------------+
|  Frontend: React + TypeScript + Zustand (apps/desktop/src)                  |
|  - Pre-Call Setup & Mic/Loopback Test | Live Call 2-Column + Compact Mode   |
|  - Post-Call 3-Part Summary, Markdown Export, Webhook Status, FTS5 Search   |
+--------------------------------------+--------------------------------------+
                                       | tauri-specta (Commands & Typed Events)
+--------------------------------------v--------------------------------------+
|  Tauri v2 Composition Root (apps/desktop/src-tauri)                         |
|  - SessionManager State Machine | Keyring Secrets | Model Manager           |
+------+------------------+------------------+-----------------+--------------+
       |                  |                  |                 |
       v                  v                  v                 v
+--------------+  +---------------+  +---------------+  +---------------------+
|audio-capture |  | stt-engine    |  | live-agent    |  | storage-export      |
|              |  |               |  |               |  |                     |
|- WASAPI Mic  |  |- LocalStt:    |  |- Metrics (0ms)|  |- SQLite (sqlx + WAL)|
|- WASAPI Loop |  |  Silero VAD   |  |- Hybrid LLM   |  |- FTS5 Full-text     |
|- rtrb (SPSC) |  |  Moonshine    |  |  (fast/strong)|  |- Crash Recovery     |
|- sonora-aec3 |  |   Streaming VI|  |- Orchestrator:|  |- Webhook Outbox     |
|- rubato 16kHz|  |  Whisper MIT  |  |  Coaching +   |  |  (HMAC + Backoff)   |
|- Local WAV   |  |  (OptIn NC)   |  |  McpContext + |  |- Markdown Exporter  |
+--------------+  |- CloudWsStt   |  |  Ask AI Tools |  +---------------------+
                  +-------+-------+  +-------+-------+
                          |                  |
                          v                  v
                 [TranscriptionProvider]  +----------+
                 Unified TranscriptEvent  | mcp-host | (rmcp: stdio / HTTP)
                                          +----------+
```

---

### 5.2. Cấu trúc Cargo Workspace (7 Crates)

```text
call-agent/
├── .agents/                    # Cài đặt leonardomso/rust-skills tại đây
├── Cargo.toml                  # Workspace manifests & clippy lints
├── crates/
│   ├── core-types/             # Domain models, enums, DTOs (serde + specta::Type)
│   ├── audio-capture/          # Thu âm 2 kênh, rtrb, sonora-aec3, rubato, WAV writer
│   ├── stt-engine/             # Trait TranscriptionProvider, Local STT (MIT + Opt-In), CloudWsStt, Model Manager
│   ├── mcp-host/               # Official rmcp client pool, stdio + Streamable HTTP, policy engine
│   ├── live-agent/             # Metrics Engine, Hybrid LLM Client, Stateful Orchestrator (Coaching + Ask AI + MCP)
│   └── storage-export/         # SQLite (sqlx + FTS5), Crash recovery, Webhook Outbox, Markdown Exporter
└── apps/
    └── desktop/
        ├── src-tauri/          # Tauri v2 app, SessionManager, tauri-specta builder, keyring
        └── src/                # React + Vite + TypeScript + Zustand + generated bindings.ts
```

---

### 5.3. Thiết kế chi tiết từng Module

#### Module 1: `crates/core-types`
Chứa toàn bộ kiểu dữ liệu dùng chung giữa các crate và tự động export sang TypeScript qua `specta::Type`:
- `SpeakerChannel`: `You` | `Them`
- `SttMode`: `Local` | `CloudWs`
- `CloudSttProviderKind`: `DeepgramNova` | `Speechmatics` | `OpenAiRealtime`
- `LanguageMode`: `Vietnamese` | `English` | `Bilingual`
- `VietnameseLocalPipeline`:
  - `MitMoonshineStreaming` *(mặc định, 100% MIT)*
  - `MitMoonshinePlusWhisperTurbo` *(100% MIT, 2-Pass chốt câu chính xác cao)*
  - `OptInNonCommercialZipformerMoonshine` *(cá nhân/phi thương mại, người dùng tự tải)*
- `TranscriptEvent`:
  ```rust
  pub struct TranscriptEvent {
      pub session_id: String,
      pub segment_id: u64,
      pub channel: SpeakerChannel,
      pub text: String,
      pub is_final: bool,
      pub start_ms: u64,
      pub end_ms: u64,
      pub language: String,
      pub engine: String, // "moonshine-streaming-vi" | "whisper-turbo" | "whisper-en" | "deepgram" | ...
  }
  ```
- `MeetingMetrics`: `you_talk_ms`, `them_talk_ms`, `you_ratio`, `you_wpm`, `them_wpm`, `overlap_count`, `monologue_alert_active`, `current_monologue_secs`.
- `CoachingCard`:
  - `id: String`
  - `kind`: `SuggestedReply` | `CoachingWarning` | `FollowUpQuestion` | `ManualAnswer`
  - `title: String`
  - `content: String`
  - `source_mcp_invocation_ids: Vec<String>` *(liên kết minh bạch các kết quả MCP đã dùng để sinh thẻ)*
  - `created_at_ms: u64`
  - `triggered_by_segment_id: Option<u64>`
- `McpInvocationOrigin`: `AutoLive` | `AskAi` | `PreCall`
- `McpToolProposal` & `McpInvocationRecord`: `id`, `origin`, `parent_ask_id: Option<String>`, `server_id`, `tool_name`, `arguments_json`, `status` (`Proposed` | `AutoRunning` | `ApprovedRunning` | `Completed` | `Rejected` | `Failed`), `result_summary`, `raw_result_json`, `duration_ms`, `created_at_ms`.
- `AskAiTurnState`: `Streaming` | `AwaitingToolApproval { ask_id, pending_proposal_id }` | `Completed` | `Failed`.
- `SummaryDocument`: `narrative_overview: String`, `key_points: Vec<KeyPointItem>`, `action_items: Vec<ActionItem>`.
- `SessionState`: `Idle` | `PreCallReady` | `Recording` | `Paused` | `Finalizing` | `Completed` | `Recovered` | `Error`.

#### Module 2: `crates/audio-capture`
1. **Lớp trừu tượng đa nền tảng (`AudioCaptureBackend`):**
   - Trait khởi tạo cặp luồng `Mic` + `SystemLoopback`, liệt kê thiết bị (`list_input_devices`, `list_output_devices`) và phát ra khung âm thanh chuẩn hóa.
   - **Hiện thực v1 (`WindowsWasapiBackend`):** Dùng crate `wasapi` (event-driven shared mode) để thu trực tiếp thiết bị Mic mặc định/được chọn và thiết bị Playback ở chế độ **WASAPI Loopback** (`AUDCLNT_STREAMFLAGS_LOOPBACK`).
   - *Thiết kế mở rộng v2:* Tách module `platform/windows.rs`, giữ sẵn cổng `platform/macos.rs` (ScreenCaptureKit / CoreAudio Process Tap) và `platform/linux.rs` (PipeWire monitor sink).
2. **An toàn luồng thời gian thực & Đồng bộ đồng hồ (Clock Alignment):**
   - Hai OS audio callback độc lập đẩy PCM thô vào hai **lock-free SPSC ring buffer (`rtrb`)** — tuyệt đối không cấp phát bộ nhớ, không khóa Mutex, không gọi async trong callback.
   - **Xử lý im lặng WASAPI Loopback:** Khi hệ thống không phát âm thanh, WASAPI loopback ngừng bắn event. Một vòng lặp DSP chuyên dụng (dedicated OS thread độ ưu tiên cao, chu kỳ 10ms theo `std::time::Instant`) đọc đồng thời từ cả 2 ring buffer: nếu `Loopback` rỗng trong khung 10ms, chủ động chèn frame `0.0_f32` đúng độ dài 10ms để giữ `You` và `Them` đồng bộ tuyệt đối về `timestamp_ms`.
3. **Chuỗi xử lý DSP & Khử vọng âm:**
   - Resample đầu vào của cả 2 kênh bằng `rubato` về **48 kHz Mono `f32`** (khung chuẩn 10ms = 480 mẫu).
   - Đưa vào **`sonora-aec3`** (phiên bản thuần Rust của WebRTC AEC3 + Noise Suppression + AGC2): dùng kênh `Them` (System Audio) làm **tín hiệu tham chiếu (Render/Far-end)** để triệt tiếng loa lọt sang kênh `You` (Mic/Near-end). Cho phép bật/tắt AEC hoặc chuyển chế độ "Đang dùng tai nghe" (giảm cường độ AEC để giữ chất âm gốc tối đa).
   - Downsample cả hai kênh đã xử lý xuống **16 kHz Mono `f32`** bằng `rubato` để cấp cho `stt-engine`, đồng thời tính toán **RMS/Peak level** mỗi 50ms phát lên UI hiển thị thanh sóng âm.
4. **Ghi âm cục bộ (Local Audio Recorder):**
   - Tùy chọn ghi âm thanh (mặc định bật, cấu hình được) qua một bounded channel đẩy frame ra writer thread ghi file WAV stereo 16-bit PCM (`Left = You`, `Right = Them`) tại `%LOCALAPPDATA%\call-agent\recordings\<meeting_id>.wav`.

#### Module 3: `crates/stt-engine`
1. **Trait hợp nhất `TranscriptionProvider`:**
   ```rust
   #[async_trait]
   pub trait TranscriptionProvider: Send + Sync {
       async fn start(&mut self, session_id: &str, cfg: SttSessionConfig)
           -> Result<mpsc::Receiver<TranscriptEvent>, SttError>;
       async fn push_audio(&self, channel: SpeakerChannel, timestamp_ms: u64, samples_16khz: &[f32])
           -> Result<(), SttError>;
       async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError>;
       async fn stop(&mut self) -> Result<(), SttError>;
   }
   ```
2. **`LocalSttProvider` (100% MIT mặc định + Opt-In mở rộng):**
   - Hai kênh `You` và `Them` chạy qua **2 thực thể `Silero VAD` riêng biệt** (`min_speech_duration`, `min_silence_duration`, `max_speech_duration = 30s`) để không lẫn trạng thái phát hiện tiếng nói giữa 2 người.
   - **Kiến trúc chia sẻ bộ nhớ:** Trọng số mô hình chỉ nạp **1 lần duy nhất** (bọc trong `Arc`), mỗi kênh sở hữu trạng thái stream / utterance buffer độc lập.
   - **Tách trait nội bộ `LocalAsrBackend`:** Cho phép chạy mượt `moonshine-streaming-tiny-vi` (MIT) qua `sherpa-onnx` (Moonshine v2) hoặc binding C API `moonshine-voice` / `ort` — trong bước đầu Phase 1 chạy benchmark thực tế trên máy Windows để chọn backend có độ trễ thấp nhất mà không thay đổi kiến trúc gọi từ `LocalSttProvider`.
   - **Quy trình Tiếng Việt mặc định (`MitMoonshineStreaming`, 100% MIT):**
     - Khi Silero VAD phát hiện bắt đầu nói, cấp `segment_id` mới cho kênh tương ứng và mở luồng streaming vào **`moonshine-ai/moonshine-streaming-tiny-vi`** (~34M params, MIT).
     - Trong lúc nói, phát các bản cập nhật tạm `is_final: false` (mỗi ~400-700ms) và khi kết thúc đoạn nói (VAD endpoint hoặc chạm ngưỡng 30s), phát bản chốt `is_final: true` cho chính `segment_id` đó.
   - **Tùy chọn Tiếng Việt 2-Pass chính xác cao (`MitMoonshinePlusWhisperTurbo`, 100% MIT):**
     - Pass 1 dùng `moonshine-streaming-tiny-vi` hiện chữ ngay (`is_final: false`), Pass 2 tại VAD endpoint đẩy utterance buffer vào hàng đợi `spawn_blocking` (concurrency = 1-2 worker) của **Whisper ONNX (`whisper-large-v3-turbo-int8`, MIT)** để chốt `is_final: true` xử lý tốt câu dài và từ chuyên ngành pha tiếng Anh (code-switching).
   - **Quy trình Tiếng Anh & Song ngữ (100% MIT):**
     - *Tiếng Anh:* Silero VAD cắt đoạn -> Whisper ONNX trong `sherpa-onnx` (`whisper-small.en` hoặc `distil-whisper-small.en`), kèm feature flag `whisper-gpu` tùy chọn dùng `whisper-rs` cho máy có GPU rời (CUDA/Vulkan).
     - *Song ngữ (`Bilingual`):* Whisper đa ngôn ngữ ONNX (`whisper-large-v3-turbo-int8` hoặc `whisper-small`), cho phép chuyển nóng `VI` / `EN` / `Bilingual` ngay trong cuộc gọi.
   - **Tùy chọn Opt-In Cá nhân / Phi thương mại (`OptInNonCommercialZipformerMoonshine`):**
     - Tắt mặc định. Chỉ hiện khi người dùng chủ động bật mục "Mô hình cộng đồng (Phi thương mại)" và bấm xác nhận cảnh báo bản quyền cho `hynt/Zipformer-30M-RNNT-Streaming-6000h` (`CC-BY-NC-ND-4.0`) hoặc `moonshine-base-vi` (`Moonshine Community License`).
3. **`CloudWsSttProvider` (Cloud WebSocket STT mở) & Cơ chế Auto-Fallback:**
   - Triển khai trực tiếp `TranscriptionProvider::push_audio`: đóng gói trực tiếp raw PCM 16 kHz `i16` (`linear16`) từ `audio-capture` đẩy lên WebSocket (`tokio-tungstenite`) của nhà cung cấp Cloud STT.
   - Để tách biệt tuyệt đối 2 người nói mà không cần diarization phía server, mở 2 luồng WS nhẹ song song cho kênh `You` và kênh `Them` (hoặc 2-channel interleaved stereo PCM tùy đặc tả provider), gán chính xác `SpeakerChannel`.
   - Adapter v1 ưu tiên **Deepgram Nova Streaming WebSocket** (hỗ trợ cả Tiếng Việt lẫn Tiếng Anh real-time, dùng API key lưu trong `keyring`); cấu trúc module sẵn sàng cho **Speechmatics** và **OpenAI Realtime Transcription**.
   - **Auto-Fallback liền mạch:** Vì `audio-capture` luôn làm chủ WASAPI, `sonora-aec3` và luồng 16 kHz PCM, nếu WebSocket của `CloudWsSttProvider` đứt và reconnect thất bại quá 5 giây (và model Local STT đã tải sẵn), `SessionManager` chuyển thẳng nguồn đích của `push_audio` sang `LocalSttProvider` trong vòng vài mili-giây mà không đứt âm thanh, không mất `MetricsEngine` và không cần khởi động lại thiết bị phần cứng.
4. **Model Manager:**
   - Lưu mô hình tại `%LOCALAPPDATA%\call-agent\models\<model_id>\`.
   - Danh mục manifest tích hợp sẵn chia rõ 2 tab: **Thương mại / MIT** (mặc định: Silero VAD, `moonshine-streaming-tiny-vi`, Whisper small.en, Whisper large-v3-turbo-int8) và **Opt-In Phi thương mại** (Zipformer-30M-RNNT-Streaming-6000h `CC-BY-NC-ND-4.0`, `moonshine-base-vi` `Moonshine Community License`), kèm kích thước, SHA-256 checksum và thanh tiến trình tải.

#### Module 4: `crates/mcp-host`
1. **Lõi giao thức (`rmcp`):**
   - Dùng `rmcp` bản mới nhất hỗ trợ client với các feature `client`, `macros`, `transport-child-process`, `transport-streamable-http-client-reqwest`.
   - Hỗ trợ 2 kiểu kết nối:
     - **Local (`stdio`):** Khởi chạy tiến trình con qua `TokioChildProcess` (ví dụ: Obsidian, Notion, GitHub, SQLite, Filesystem, Docs nội bộ).
     - **Remote (`Streamable HTTP / SSE`):** Kết nối tới server từ xa qua `StreamableHttpClientTransport` kèm header Authorization lấy từ `keyring`.
2. **Quản lý Pool & Chính sách an toàn Tool:**
   - Cấu hình danh sách server lưu tại `%LOCALAPPDATA%\call-agent\config\mcp_servers.json`.
   - Tự động kiểm tra kết nối khi bắt đầu cuộc gọi (`list_tools`), giữ phiên kết nối nóng, và tự khởi động lại nếu tiến trình con bị thoát bất ngờ (tối đa 3 lần).
   - **Phân loại quyền thực thi theo từng tool:**
     - `AutoReadOnly`: Tự động thực thi không cần hỏi nếu tool có annotation `read_only_hint == Some(true)` hoặc được người dùng gắn nhãn an toàn trong Settings.
     - `RequireApproval`: Mặc định cho mọi tool tạo/sửa/xóa/gửi tin hoặc chưa rõ `read_only_hint`; hệ thống chỉ phát sự kiện đề xuất lên UI để nhân viên bấm **Chạy** hoặc **Bỏ qua**.
     - `Disabled`: Ẩn hoàn toàn khỏi catalog gửi cho LLM.

#### Module 5: `crates/live-agent` (Stateful Live Agent Orchestrator)
1. **Metrics Engine (Deterministic, chạy mỗi 1000ms, 0ms latency):**
   - Tính trực tiếp từ khung VAD/Audio và chuỗi `TranscriptEvent`:
     - Thời lượng nói tích lũy & tỷ lệ phần trăm `You` vs `Them`.
     - Tốc độ nói (WPM = số từ trong cửa sổ trượt 60s gần nhất / phút) riêng cho từng kênh.
     - Phát hiện **độc thoại (`monologue`)**: cảnh báo nếu một kênh nói liên tục quá `monologue_threshold_secs` (mặc định 90 giây, trừ khoảng nghỉ < 2 giây).
     - Phát hiện **ngắt lời / nói chồng (`overlap`)**: ghi nhận khi cả 2 kênh cùng có hoạt động VAD kéo dài `>= 400ms`.
2. **Hybrid LLM Client (`reqwest`):**
   - Giao diện hợp nhất hỗ trợ `OpenAiCompatible` (OpenAI, Gemini OpenAI endpoint, OpenRouter, Ollama `localhost:11434/v1`, LM Studio `localhost:1234/v1`) và `AnthropicNative` (`/v1/messages`).
   - Hỗ trợ SSE streaming, Tool Calling chuẩn và JSON Schema Structured Output.
   - Cấu hình **2 profile tách biệt**:
     - `fast_profile`: dùng model nhẹ/nhanh cho vòng lặp Live (Router, Coaching, Ask AI).
     - `strong_profile`: dùng model mạnh cho Post-Call Summary 3 phần.
3. **Bộ nhớ Ngữ cảnh Live & `McpContextStore` (Gắn kết theo quyết định `3a`):**
   - Duy trì state tập trung cho phiên họp đang chạy gồm 4 thành phần nạp vào mọi lượt suy luận Live:
     1. **Pre-call brief:** mục tiêu cuộc họp và dữ liệu đã kéo trước cuộc gọi.
     2. **Rolling summary:** bản nén tự động mỗi 10 đoạn `is_final` để giữ độ dài prompt ổn định.
     3. **Sliding transcript window:** 3 phút transcript `is_final` gần nhất.
     4. **`McpContextStore`:** lưu các kết quả MCP vừa hoàn tất (`AutoReadOnly` hoặc đã duyệt) trong phiên. Mỗi mục được nén tối đa ~300 token kèm `invocation_id` và tên tool; tổng ngân sách context MCP giữ ở mức ~1,500 token (loại bỏ bớt mục cũ nhất ít liên quan theo chính sách LRU nếu vượt ngưỡng).
4. **Live Coaching Loop (có sử dụng dữ liệu MCP):**
   - Kích hoạt theo sự kiện khi có đoạn `is_final` mới từ `Them` (hoặc sau khi `You` kết thúc lượt), gộp sự kiện với debounce `4 giây`, khoảng nghỉ tối thiểu `15 giây` giữa 2 thẻ tự động (cấu hình được).
   - Prompt Live Coaching đọc cả **3 phút transcript + `McpContextStore`**, giúp thẻ `SuggestedReply` hoặc `FollowUpQuestion` tổng hợp trực tiếp số liệu khách hàng/tài liệu kỹ thuật vừa kéo về từ Notion/CRM/GitHub.
   - Gắn `source_mcp_invocation_ids` vào `CoachingCard` để hiển thị rõ nguồn dữ liệu ngay trên thẻ giao diện và lưu vết xuống SQLite.
5. **Tác nhân MCP tự động phát hiện nhu cầu thông tin (Background 2-Tier Pipeline):**
   - **Tầng 1 (Fast Intent Router):** Trên các đoạn `is_final` mới (gom tối đa 5s), gửi ngữ cảnh ngắn + danh sách rút gọn các tool MCP đang bật cho `fast_profile` với JSON output: `{"action": "none"}` hoặc một đề xuất `{"action": "invoke", "server_id": "...", "tool_name": "...", "arguments": {...}, "reason": "..."}`.
   - **Tầng 2 (Guardrails & Execution):**
     - *Deduplication:* Băm `(tool_name, canonical_json_args)` vào bộ nhớ phiên; không gọi trùng trong vòng 10 phút trừ khi người dùng bấm chạy lại.
     - *Cooldown & Timeout:* Tối đa 1 lần gọi tự động cho cùng `tool_name` mỗi 30 giây; timeout thực thi = 10 giây.
     - Tool `AutoReadOnly`: thực thi ngay -> tóm tắt -> cập nhật đồng thời `McpContextStore`, `McpResultEvent` và SQLite (kích hoạt nhẹ luồng Coaching nếu tìm thấy thông tin quan trọng).
     - Tool `RequireApproval`: phát `McpToolProposed` (`origin: AutoLive`) lên UI chờ người dùng bấm **Chạy** hoặc **Bỏ qua**; khi bấm **Chạy**, kết quả cũng được nạp vào `McpContextStore`.
6. **Luồng `Hỏi AI ngay` (`Ask AI`) có hỗ trợ MCP Tool Calling (theo quyết định `3a`):**
   - Khi người dùng gửi câu hỏi trong thanh `Hỏi AI ngay`, Orchestrator khởi tạo một lượt hội thoại ngắn (bỏ qua cooldown của Coaching) với ngữ cảnh `(Transcript + McpContextStore + danh sách MCP tools bật)`.
   - Nếu LLM yêu cầu gọi tool:
     - Gặp `AutoReadOnly`: tự động gọi `mcp-host`, ghi `mcp_invocations` (`origin: AskAi`, `parent_ask_id`), đưa kết quả vào vòng hội thoại kế tiếp và stream câu trả lời cuối thành thẻ `ManualAnswer` (gắn `source_mcp_invocation_ids`).
     - Gặp `RequireApproval`: tạm dừng phiên `Ask AI` ở trạng thái `AwaitingToolApproval` và phát `McpToolProposed` gắn `parent_ask_id`. Ngay khi người dùng bấm **Chạy** (hoặc **Bỏ qua**), Orchestrator tự động nối lại vòng LLM để trả lời hoàn chỉnh cho câu hỏi đó.
   - Giới hạn cứng **`max_tool_steps = 3`** bước gọi tool nối tiếp trong một lượt `Ask AI` để tránh vòng lặp vô hạn hoặc treo phiên.
7. **Post-Call Summarizer:**
   - Khi kết thúc cuộc gọi, chạy `strong_profile` trên toàn bộ bản ghi 2 kênh + danh sách `mcp_invocations` + metrics tổng kết (nếu cuộc họp quá dài vượt ngữ cảnh model, tự động tóm tắt Map-Reduce theo từng khối 20 phút rồi hợp nhất) để trả về `SummaryDocument` gồm đúng 3 phần chuẩn hóa.

#### Module 6: `crates/storage-export`
1. **Cơ sở dữ liệu SQLite (`sqlx`):**
   - Đường dẫn: `%LOCALAPPDATA%\call-agent\data\meetings.db`.
   - Khởi động bật `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;`.
   - **Lược đồ bảng cốt lõi:**
     - `meetings`: `id TEXT PK, title TEXT, started_at INTEGER, ended_at INTEGER, duration_ms INTEGER, status TEXT, stt_mode TEXT, language_mode TEXT, audio_path TEXT, pre_call_brief TEXT, metrics_json TEXT`.
     - `transcript_segments`: `id INTEGER PK, meeting_id TEXT FK, segment_id INTEGER, channel TEXT, text TEXT, start_ms INTEGER, end_ms INTEGER, engine TEXT, created_at INTEGER`.
     - `live_insights`: `id TEXT PK, meeting_id TEXT FK, kind TEXT, title TEXT, content TEXT, triggered_by_segment_id INTEGER, source_mcp_invocation_ids_json TEXT, created_at INTEGER`.
     - `mcp_invocations`: `id TEXT PK, meeting_id TEXT FK, origin TEXT, parent_ask_id TEXT, server_id TEXT, tool_name TEXT, arguments_json TEXT, status TEXT, result_summary TEXT, raw_result_json TEXT, duration_ms INTEGER, created_at INTEGER`.
     - `meeting_summaries`: `meeting_id TEXT PK FK, narrative_overview TEXT, key_points_json TEXT, action_items_json TEXT, model_used TEXT, updated_at INTEGER`.
     - `webhook_endpoints`: `id TEXT PK, name TEXT, platform TEXT, url TEXT, secret_ref TEXT, enabled INTEGER, auto_send_on_complete INTEGER`.
     - `webhook_outbox`: `id TEXT PK, meeting_id TEXT FK, endpoint_id TEXT FK, payload_json TEXT, status TEXT, attempt_count INTEGER, next_retry_at INTEGER, last_error TEXT, created_at INTEGER, updated_at INTEGER`.
     - **Chỉ mục FTS5:** Bảng ảo `meetings_fts` lập chỉ mục tiêu đề, `transcript_segments.text` và `meeting_summaries.narrative_overview` phục vụ tìm kiếm toàn văn tức thì dưới 20ms.
2. **Lưu gia tăng & Khôi phục sau sự cố (Crash Recovery):**
   - Mỗi `TranscriptEvent` có `is_final == true`, mỗi `CoachingCard` và mỗi `McpInvocationRecord` được chèn ngay xuống SQLite trong phiên.
   - Khi ứng dụng khởi động lại, quét bảng `meetings` tìm bản ghi còn `status = 'recording'` -> chuyển thành `'recovered'` và hiển thị hộp thoại cho người dùng xem lại bản ghi đã lưu hoặc chạy bổ sung bước tóm tắt 3 phần.
3. **Webhook Dispatcher (n8n, Zapier, CRM):**
   - Worker nền của Tokio quét `webhook_outbox` mỗi 5 giây khi có tác vụ đến hạn.
   - Ký payload bằng `HMAC-SHA256` với secret lấy từ `keyring` theo `secret_ref`, đính kèm header `X-CallAgent-Signature: sha256=<hex>` và `X-CallAgent-Event: meeting.completed`.
   - Cấu trúc payload JSON thống nhất gồm: `meeting_id`, `title`, `started_at`, `ended_at`, `metrics`, `summary` (3 phần), `mcp_invocations`, `transcript` (mảng segment theo thời gian).
   - Cơ chế retry backoff lũy tiến: `5s -> 30s -> 2m -> 10m -> 1h` (tối đa 5 lần; quá 5 lần đánh dấu `failed` và cho phép bấm **Gửi lại** thủ công trên UI).
4. **Markdown Exporter:**
   - Tạo file `.md` (tên mặc định `YYYY-MM-DD_HH-mm_<slug>.md` vào thư mục xuất cấu hình sẵn hoặc hộp thoại Save As) theo mẫu chuẩn Obsidian/Notion:
     - **YAML Frontmatter:** `id`, `title`, `date`, `duration`, `stt_engine`, `talk_ratio_you`, `talk_ratio_them`, `tags`.
     - **Phần 1: Tổng quan tường thuật**
     - **Phần 2: Các điểm chính** (kèm timestamp tham chiếu dạng `[MM:SS]`)
     - **Phần 3: Các mục hành động** (danh sách checkbox `- [ ] [Người phụ trách] Nội dung (Hạn: ..., Ưu tiên: ...)`)
     - **Thông tin tình báo & Tra cứu MCP trong cuộc họp** (liệt kê tool đã kích hoạt, nguồn gốc `auto_live`/`ask_ai` và kết quả tóm tắt)
     - **Bản ghi đầy đủ (Full Transcript):** từng dòng `[MM:SS] **Bạn**: ...` / `[MM:SS] **Họ**: ...`

#### Module 7: `apps/desktop` (Tauri v2 + `tauri-specta` + React/Zustand)
1. **Cầu nối an toàn kiểu `tauri-specta`:**
   - Toàn bộ Commands (`start_meeting`, `pause_meeting`, `stop_meeting`, `ask_ai_now`, `approve_mcp_tool`, `reject_mcp_tool`, `export_markdown`, `retry_webhook`, `search_meetings`, `download_model`, `test_audio_devices`, ...) và Events (`AudioMeterEvent`, `TranscriptEvent`, `MetricsEvent`, `CoachingCardEvent`, `AskAiTurnStateEvent`, `McpProposalEvent`, `McpResultEvent`, `SessionStateEvent`, `ModelDownloadProgressEvent`) được xuất tự động ra `apps/desktop/src/bindings.ts` khi build ở chế độ debug.
2. **Kiến trúc Zustand Stores (4 stores):**
   - `useSessionStore`: `sessionState`, thiết bị Mic/Output đang chọn, mức âm lượng RMS 2 kênh, chế độ STT/Ngôn ngữ hiện tại, thông báo fallback.
   - `useTranscriptStore`: bản đồ `segments` theo `segment_id` hỗ trợ cập nhật mượt tại chỗ khi `is_final: false` được thay thế bằng `is_final: true`, tự động cuộn thông minh.
   - `useIntelligenceStore`: `metrics` trực tiếp, danh sách `coachingCards` (hiển thị badge dẫn nguồn `source_mcp_invocation_ids`), trạng thái `askAiTurn`, hàng đợi `mcpProposals` chờ duyệt và `mcpResults`.
   - `useSettingsStore`: cấu hình Hybrid LLM (`fast_profile`, `strong_profile`), cấu hình `CloudWsSttProvider`, danh sách Local STT models (MIT vs Opt-In), danh sách MCP servers + phân quyền tool, danh sách Webhook endpoints.
3. **Luồng 3 màn hình chính:**
   - **Pre-Call:** Chọn Mic & Loa, đồng hồ đo mức âm thanh 2 kênh trực tiếp (kiểm tra nhanh không bị lọt vọng), chọn Local STT (MIT mặc định / Opt-In phi thương mại) hoặc Cloud WS STT, nhập mục tiêu cuộc họp / chạy nhanh MCP chuẩn bị tài liệu trước khi bấm **Bắt đầu ghi âm**.
   - **Live Call:** Giao diện 2 cột rõ ràng (Trái: Thanh Metrics + Transcript 2 kênh phân màu **Bạn** / **Họ** có nhãn `Đang nghe...` vs `Đã chốt`; Phải: Thẻ Live Coaching kèm nguồn MCP, Thẻ kết quả MCP, Thẻ đề xuất MCP cần duyệt 1 chạm và ô nhập **Hỏi AI ngay** có hiển thị trạng thái chờ duyệt tool nếu có). Có nút chuyển sang **Cửa sổ nổi thu gọn (Compact Always-on-Top)**.
   - **Post-Call & History:** Xem/chỉnh sửa trực tiếp 3 phần Tóm tắt, trạng thái gửi Webhook tới n8n/Zapier/CRM (kèm nút gửi lại), nút **Xuất Markdown**, và thanh tìm kiếm FTS5 tra cứu toàn bộ cuộc họp cũ.

---

### 5.4. Máy trạng thái phiên họp (Session Lifecycle State Machine)

```text
  [Idle]
    | (Mở màn hình Pre-Call / Kiểm tra thiết bị)
    v
  [PreCallReady]
    | (Nhấn Bắt đầu -> Khởi tạo Audio + STT + MCP Pool + SQLite row)
    v
  [Recording] <--------> [Paused] (Ngưng đẩy audio vào STT, giữ phiên SQLite)
    |   ^
    |   +--- (Auto-Fallback nếu Cloud STT WS đứt > 5s sang Local STT)
    |
    | (Nhấn Kết thúc -> Flush bộ đệm VAD/STT cuối cùng)
    v
  [Finalizing] (Chạy Post-Call Summary 3 phần -> Đưa vào webhook_outbox)
    |
    v
  [Completed] (Hiển thị màn hình Post-Call, sẵn sàng Xuất Markdown)

  * Nhánh ngoại lệ: Khi mở app phát hiện bản ghi status='recording' do crash -> [Recovered]
```

---

### 5.5. Lộ trình triển khai theo 4 giai đoạn

- **Phase 1: Nền tảng Rust, Thu âm 2 kênh & Local STT Core (MIT)**
  - Thiết lập Cargo workspace + cài `leonardomso/rust-skills` + lints.
  - Hiện thực `audio-capture` (Windows WASAPI Mic + Loopback, silence alignment, `rtrb`, `sonora-aec3`, `rubato` 16 kHz, WAV recorder).
  - Benchmark nhanh runtime `moonshine-streaming-tiny-vi` (`sherpa-onnx` vs `moonshine-voice`/`ort`) và hiện thực `LocalSttProvider` (`Silero VAD` + `moonshine-streaming-tiny-vi` + `Whisper ONNX MIT`, kèm cấu hình Opt-In) + CLI test harness chạy kiểm thử độ trễ và chống vọng trên bộ WAV fixture 2 kênh.
- **Phase 2: Tauri v2, Lưu trữ SQLite, Post-Call Summary & Export**
  - Khung `apps/desktop` (Tauri v2 + `tauri-specta` + React + Zustand).
  - Hiện thực `storage-export` (`sqlx`, WAL, FTS5, crash recovery, Markdown Exporter, `webhook_outbox` + HMAC).
  - Hiện thực Hybrid LLM Client + màn hình Pre-Call, Live Transcript cơ bản và Post-Call 3 phần.
- **Phase 3: Stateful Live Orchestrator & Tác nhân MCP**
  - Hiện thực Metrics Engine (0ms) + `McpContextStore` + Live Coaching Loop (có tổng hợp dữ liệu MCP).
  - Hiện thực `mcp-host` (`rmcp` stdio + Streamable HTTP) + 2-Tier MCP Auto-Trigger + luồng `Hỏi AI ngay` hỗ trợ gọi tool MCP (kèm tạm dừng chờ duyệt `RequireApproval`, trần `max_tool_steps = 3`) + chế độ Compact Always-on-Top.
- **Phase 4: Cloud WebSocket STT, Auto-Fallback & Model Manager**
  - Hiện thực `CloudWsSttProvider` (Deepgram Nova Streaming WebSocket nhận raw PCM 16 kHz, adapter mở cho Speechmatics / OpenAI Realtime) + Auto-Fallback sang Local STT sau 5 giây.
  - Hoàn thiện Model Manager (tách rõ tab MIT vs Opt-In Phi thương mại, tải model có progress bar, kiểm tra SHA-256) và kiểm thử tích hợp toàn trình.

---

## 6. Những phần để lại cho người triển khai (What's Left to the Builder)

Các chi tiết triển khai sau đây được chủ động để người lập kế hoạch và phát triển quyết định cụ thể theo bối cảnh kỹ thuật:
1. **Hệ thống thiết kế UI chi tiết:** Bảng màu, typography, chọn thư viện UI (ví dụ Tailwind CSS + shadcn/ui), bố cục responsive và hoạt ảnh cụ thể của giao diện 3 màn hình và chế độ cửa sổ thu gọn.
2. **Nội dung System Prompt chi tiết:** Câu chữ cụ thể cho Prompt Live Coaching (có đọc `McpContextStore`), Prompt MCP Tier-1 Intent Router, Prompt `Hỏi AI ngay`, và Prompt Post-Call Summary (miễn tuân thủ cấu trúc JSON Schema đầu ra, giới hạn ngân sách token và cơ chế chống vòng lặp).
3. **Tinh chỉnh tham số thực nghiệm âm thanh/STT:** Lựa chọn runtime tối ưu cho `LocalAsrBackend` với `moonshine-streaming-tiny-vi`, ngưỡng chính xác của Silero VAD (`threshold`, `min_silence_duration_ms`), và tần suất cập nhật partial event trên từng phần cứng.
4. **Chi tiết SQL Migrations & Bộ Test Fixture:** Cách viết từng file migration tuần tự cho `sqlx` và bộ file audio WAV 2 kênh mẫu (giả lập tiếng nói chồng và tiếng vọng loa) để chạy automated test không cần mic vật lý.

---

## 7. Tổng hợp các quyết định đề xuất (Architect's Calls)

Các lựa chọn kỹ thuật dưới đây đã được chốt cùng người dùng hoặc đề xuất làm mặc định để đảm bảo tính nhất quán và khả thi trên Windows v1:
1. **Windows-first WASAPI + kiến trúc mở rộng:** Triển khai trước trên Windows 10/11 (MSVC) dùng crate `wasapi` và `AudioCaptureBackend` trait để gắn macOS/Linux ở v2.
2. **Khử vọng thuần Rust (`sonora-aec3`):** Dùng port Rust của WebRTC AEC3 thay vì link thư viện C++ WebRTC gốc để tránh rủi ro biên dịch trên Windows.
3. **`sherpa-onnx` chế độ `shared` DLL:** Tránh xung đột CRT `/MT` và `/MD` với Tauri/WebView2 trên Windows.
4. **Pipeline Local STT mặc định 100% MIT (`1b`):** Dùng `moonshine-streaming-tiny-vi` (MIT) + Whisper ONNX (MIT) làm mặc định sẵn sàng cho phân phối thương mại; giữ `Zipformer-30M-RNNT-Streaming-6000h` (`CC-BY-NC-ND-4.0`) và `moonshine-base-vi` (`Moonshine Community License`) dưới dạng tùy chọn Opt-In phi thương mại do người dùng tự tải.
5. **Cloud STT qua WebSocket mở, dời VideoDB sang v2 (`2a`):** Dùng `CloudWsSttProvider` (Deepgram Nova Streaming / Speechmatics / OpenAI Realtime) nhận thẳng raw PCM 16 kHz từ Rust để giữ trọn `sonora-aec3`, `MetricsEngine` và `Auto-Fallback` 5 giây; VideoDB SDK 0.3.0 và visual indexing chuyển sang v2.
6. **Stateful Live Agent Orchestrator gắn MCP với Live Coaching & `Hỏi AI ngay` (`3a`):** Kết quả MCP trong phiên được nạp vào `McpContextStore` để Live Coaching dùng ngay, và nút `Hỏi AI ngay` hỗ trợ tool-calling MCP (tự động với `read_only`, tạm dừng duyệt 1 chạm với `RequireApproval`, trần `max_tool_steps = 3`).
7. **Hybrid LLM tách 2 profile + adapter Anthropic riêng:** Dùng chuẩn OpenAI-compatible làm xương sống cho Cloud & Ollama/LM Studio, kèm adapter riêng cho Anthropic native API.
8. **Quy tắc an toàn MCP mặc định:** Tự động chạy tool có `read_only_hint == true` (hoặc được người dùng cho phép), mọi tool có nguy cơ thay đổi dữ liệu/gửi tin đều phải qua bước bấm duyệt 1 chạm.
9. **Quản lý bí mật qua Windows Credential Manager (`keyring`):** Không lưu API key hay Webhook secret dạng văn bản thuần trong SQLite.
