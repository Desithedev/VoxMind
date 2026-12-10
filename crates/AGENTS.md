# Boundary Rules: `crates/` (Backend Core & Adapters)

- **Phạm vi:** chỉ chứa domain types (`core-types`), Ports/Traits, và Adapters thuần Rust (`audio-capture`, `stt-engine`, `mcp-host`, `live-agent`, `storage-export`).
- **Cấm:** không phụ thuộc vào `tauri`, `tauri-specta` runtime, hay code UI frontend.
- **Thiết kế OOP / Hexagonal:** mở rộng hành vi mới bằng cách thêm struct mới implement trait Port hiện có (`AudioCaptureBackend`, `TranscriptionProvider`, `CloudSttDialect`, `LocalAsrBackend`, `VadSegmenter`, `LlmProtocolAdapter`, `McpConnector`, `SecretStore`) thay vì nhồi nhánh điều kiện vào file lớn.
- **Kích thước file:** mọi file `.rs` trong `src/` phải `<= 500` dòng.
- **An toàn:** zero `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unimplemented!`/`unsafe` trong non-test Rust; mọi lỗi thư viện dùng `thiserror` và ẩn toàn bộ secret.
