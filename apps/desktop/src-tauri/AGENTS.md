# Boundary Rules: `apps/desktop/src-tauri/` (Backend Application & IPC Layer)

- **Phạm vi:** Composition Root (`lib.rs`), Application Facade & Domain Services (`session/`), IPC DTOs (`dto/`), Tauri Commands (`commands/`), và Typed Events (`events.rs`).
- **Trách nhiệm:** nối các crate lõi với Tauri v2, `tauri-specta`, `KeyringSecretStore`, và quản lý vòng đời phiên họp. Không viết mã React/CSS trong thư mục này.
- **Contract BE-FE:** mọi thay đổi DTO/Command/Event phải xuất lại `apps/desktop/src/bindings.ts` qua `export_typescript_bindings` và pass bài test đồng bộ bindings.
- **Kích thước file:** mọi file `.rs` trong `src/` phải `<= 500` dòng; chia theo domain (`session`, `intelligence`, `mcp`, `meetings`, `webhooks`, `settings`, `models`).
- **Bảo mật:** DTO trả về FE chỉ chứa cờ `has_api_key` / `has_auth_token` / `has_secret`, tuyệt đối không trả secret thô.
