---
description: Quy tắc gốc của dự án CALL — tham chiếu 2 sổ tri thức, ranh giới module và Quality Gates.
---

# AGENTS.md — CALL Project Root Rules

Đọc trước khi sửa bất kỳ file nào trong dự án:

1. **Bộ luật quy trình Vibe Coding:** [.agents/rules/vibe-coding-workflow.md](.agents/rules/vibe-coding-workflow.md) (tự động nạp `always_on`).
2. **Sổ 1 — Sổ Quyết Định (Bất biến):** [docs/DECISIONS.md](docs/DECISIONS.md) (`<= 500` dòng/file BE, zero `unwrap`/`expect`/`panic`/`unsafe`, zero secret plaintext, zero drift `bindings.ts`, không sửa thẳng trên `main`/`master`).
3. **Sổ 2 — Sổ Làm Việc & Sơ Đồ Module:** [docs/WORKLOG.md](docs/WORKLOG.md) (cập nhật ngay sau mỗi milestone/refactor; xem thêm [docs/CODEX_HANDOFF.md](docs/CODEX_HANDOFF.md) khi chuyển phiên sang Codex).
4. **Hướng dẫn theo vùng (chỉ sửa đúng vùng được giao):**
   - Pure Rust Core: [crates/AGENTS.md](crates/AGENTS.md)
   - Desktop Backend (Tauri): [apps/desktop/src-tauri/AGENTS.md](apps/desktop/src-tauri/AGENTS.md)
   - Desktop Frontend (React/Zustand): [apps/desktop/src/AGENTS.md](apps/desktop/src/AGENTS.md)
5. **Cổng kiểm định bắt buộc trước khi commit/merge:**
   ```powershell
   $env:CARGO_BUILD_JOBS = "1"
   powershell -ExecutionPolicy Bypass -File scripts/quality-gates.ps1
   ```
   Mọi thay đổi chỉ được báo hoàn tất khi toàn bộ 10 gates trong `scripts/quality-gates.ps1` báo `ALL QUALITY GATES PASSED!`.
