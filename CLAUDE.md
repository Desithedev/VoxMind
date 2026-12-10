# CALL — Rust Live Meeting Agent (Workspace Guide)

Đọc nhanh 2 sổ tri thức trước khi sửa code:
- **Sổ 1 (Bất biến):** `docs/DECISIONS.md`
- **Sổ 2 (Đang làm & bản đồ module):** `docs/WORKLOG.md`

## Quy tắc cốt lõi

1. **Không sửa thẳng trên `master`/`main`.** Luôn làm việc trên nhánh riêng và chạy `powershell -ExecutionPolicy Bypass -File scripts/quality-gates.ps1` xanh 100% trước khi commit/merge.
2. **Tối đa 500 dòng/file** đối với mọi file `.rs` trong `crates/*/src/**` và `apps/desktop/src-tauri/src/**`.
3. **Tôn trọng ranh giới vùng:**
   - `crates/` -> xem `crates/AGENTS.md` (BE Core & Adapters, không phụ thuộc Tauri).
   - `apps/desktop/src-tauri/` -> xem `apps/desktop/src-tauri/AGENTS.md` (BE Application Facade & Tauri IPC).
   - `apps/desktop/src/` -> xem `apps/desktop/src/AGENTS.md` (FE thuần React/Zustand, không viết nghiệp vụ BE).
4. **Rust chuẩn mực:** tuân thủ `.agents/skills/rust-skills/SKILL.md`; cấm `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, `unsafe` trong non-test Rust; cấm `MutexGuard` qua `.await`; cấm lộ secret plaintext; cấm ký tự `U+00B7`.
5. **Zero Test Bypass:** không xóa, không bỏ qua, không làm yếu test hiện có.
