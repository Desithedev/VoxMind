# Sổ 1: Sổ Quyết Định Bất Biến (Architecture & Engineering Decisions)

**Dự án:** Rust Live Meeting Agent (`CALL`)
**Mô hình:** Modular Monolith + Hexagonal Architecture (Ports & Adapters, Trait-based OOP trong Rust)
**Nền tảng mục tiêu v1:** Windows 10/11 x64 MSVC (chuẩn bị sẵn Port cho macOS/Linux v2)

---

## 1. Luật Tổ Chức Mã Nguồn (Bắt buộc — Máy kiểm qua `scripts/quality-gates.ps1`)

1. **Giới hạn kích thước file BE:** Mọi file `.rs` trong `crates/*/src/**` và `apps/desktop/src-tauri/src/**` **tối đa 500 dòng**. Vượt quá phải tách thành module/submodule rõ trách nhiệm (hoặc đưa test tích hợp ra thư mục `tests/`).
2. **Quy trình Git an toàn:** Không sửa thẳng trên `master`/`main`. Mọi thay đổi thực hiện trên nhánh tính năng/refactor cô lập, pass đủ Quality Gates và qua Adversarial Review trước khi merge.
3. **DRY & Single Responsibility:** Mỗi module sở hữu đúng 1 trách nhiệm (1 Adapter, 1 Domain Repository, 1 Domain Service, hoặc 1 Port Trait). Không viết trùng logic giữa các crate.
4. **Ranh giới 3 vùng (trong 1 Modular Monolith workspace):**
   - `crates/*`: BE Core (Domain Types, Ports/Traits) và Adapters (WASAPI, Sherpa-ONNX, Cloud WS STT, Hybrid LLM, `rmcp`, SQLite/Keyring/Markdown). Không phụ thuộc Tauri.
   - `apps/desktop/src-tauri/`: BE Application Layer (Facade `SessionManager`, Domain Services, DTOs, Tauri IPC Commands, `tauri-specta` bindings). Không chứa code UI React.
   - `apps/desktop/src/`: Frontend thuần giao diện (React + TypeScript + Zustand), giao tiếp BE duy nhất qua `src/bindings.ts` do `tauri-specta` sinh tự động. Không tự viết logic nghiệp vụ hoặc lưu trữ bí mật.
5. **Kỷ luật định dạng & ký tự:** Không sử dụng ký tự middle dot (`U+00B7`) ở bất kỳ file được theo dõi nào trong repo.

---

## 2. Luật Kỹ Thuật Rust (`leonardomso/rust-skills`)

1. **Cấm panic ở runtime:** Cấm tuyệt đối `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, `unsafe` trong toàn bộ code Rust non-test (`clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`).
2. **Cấm deadlock async:** Cấm giữ `std::sync::MutexGuard` qua điểm `.await` (`clippy::await_holding_lock = "deny"`).
3. **Bounded Backpressure:** Mọi kênh bất đồng bộ phải dùng bounded channel (`tokio::sync::mpsc::channel` hoặc `rtrb` SPSC cho audio callback). Tuyệt đối không dùng unbounded channel trên luồng audio/transcript/events.
4. **Tài liệu công khai:** `#![warn(missing_docs)]` bắt buộc sạch 0 warning (`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`).
5. **Bản quyền thương mại:** Pipeline mặc định 100% giấy phép mở tương thích thương mại (MIT/Apache-2.0/BSD/ISC). Zero dependency copyleft (`GPL`/`AGPL`/`LGPL`) ở runtime. Mô hình phi thương mại (`Zipformer-30M-RNNT-Streaming-6000h`, `moonshine-base-vi`) chỉ là Opt-In khi `non_commercial_license_accepted == true` (chặn cả lúc tải lẫn lúc khởi chạy).

---

## 3. Luật Bảo Mật & Dữ Liệu

1. **Quản lý bí mật:** Mọi API key (LLM, Cloud STT), MCP Bearer token và Webhook HMAC secret chỉ lưu trong OS Credential Manager qua `SecretStore` (`keyring`). Tuyệt đối không lưu plaintext trong SQLite, `settings.json`, `mcp_servers.json`, DTOs, frontend state, logs, `Debug` output hay thông báo lỗi.
2. **Kiểm tra URL & Đường dẫn:**
   - LLM/Webhook/MCP HTTP: chỉ `http`/`https`, cấm nhúng userinfo (`username`/`password`).
   - Cloud STT WS: bắt buộc `wss://` cho host từ xa; chỉ cho phép `ws://` trên loopback (`localhost`, `127.0.0.1`, `[::1]`), cấm userinfo.
   - File/Model: kiểm tra path traversal, symlink containment, Windows ADS (`:`) và tên thiết bị dành riêng.
3. **An toàn MCP & Ask AI:**
   - Tool MCP mặc định từ chối (`RequireApproval`), chỉ tự chạy `AutoReadOnly`.
   - `stdio` MCP khởi chạy trực tiếp không qua shell (`cmd.exe`/`sh`).
   - Timeout 10s, tối đa 3 lần restart/server, trần cứng `HARD_MAX_ASK_AI_TOOL_STEPS = 3`.

---

## 4. Luật Kiểm Thử & Review

1. **Zero Test Bypass:** Tuyệt đối không xóa, làm yếu, bỏ qua hoặc thêm `#[ignore]` vào bất kỳ test nào (duy nhất 1 test phần cứng `test_windows_wasapi_lists_devices_smoke` có sẵn từ Phase 1 được `#[ignore]`).
2. **TDD cho sửa lỗi:** Mọi bug/lỗ hổng phát hiện trong audit phải có regression test đỏ trước khi viết bản vá tối thiểu.
3. **Adversarial Review theo Blast Radius:** Phân tách Trunk Code (Core/Ports/SessionManager/DB/Security) và Leaf Code (Adapter/View cô lập). Review cuối cùng thực hiện bởi sub-agent độc lập không chia sẻ lịch sử chat.
