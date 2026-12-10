# Boundary Rules: `apps/desktop/src/` (Frontend UI Only)

- **Phạm vi:** chỉ chứa giao diện React + TypeScript + Zustand (`views/`, `stores/`, `utils/`, `index.css`).
- **Cấm:** không viết logic truy cập DB, audio DSP, STT, MCP transport hay lưu secret lâu dài trong store/localStorage.
- **Contract:** mọi lời gọi backend và lắng nghe sự kiện phải đi qua `src/bindings.ts` (file sinh tự động từ Rust — không sửa tay `src/bindings.ts`).
- **Chất lượng:** phải pass `pnpm --dir apps/desktop exec tsc --noEmit`, `pnpm --dir apps/desktop test`, và `pnpm --dir apps/desktop build`; không sử dụng ký tự `U+00B7`.
