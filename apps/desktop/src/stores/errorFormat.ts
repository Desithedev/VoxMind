import type { AppError } from "../bindings";

/** Formats typed Tauri backend errors and unexpected rejections into readable UI messages. */
export function formatAppError(err: unknown): string {
  if (typeof err === "string") {
    return err;
  }
  if (err instanceof Error) {
    return err.message;
  }
  if (typeof err === "object" && err !== null && "kind" in err) {
    const typed = err as AppError;
    switch (typed.kind) {
      case "invalid_state":
        return `Trạng thái phiên (${typed.message.from}) không hỗ trợ thao tác "${typed.message.action}".`;
      case "session_already_active":
        return "Đang có một cuộc họp hoạt động. Vui lòng tạm dừng hoặc kết thúc phiên hiện tại trước.";
      case "no_active_session":
        return "Không có cuộc họp nào đang hoạt động.";
      case "audio":
      case "stt":
      case "storage":
      case "agent":
      case "mcp":
      case "secret_store":
      case "invalid_input":
      case "io":
      case "internal":
        return typed.message;
      default:
        return "Đã xảy ra lỗi không xác định từ hệ thống.";
    }
  }
  return "Đã xảy ra lỗi không xác định.";
}
