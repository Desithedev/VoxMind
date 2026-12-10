---
trigger: always_on
description: Quy trình Vibe Coding chuẩn kỹ thuật (5 lớp tư duy, 2 sổ tri thức, phản biện & lập kế hoạch, Quality Gates, Blast Radius Review, 5 nhóm kiến trúc, và Policy phanh cấm).
---

# Vibe Coding Engineering Rules & Policies

Nguyên tắc gốc: **Quy trình quyết định chất lượng.** Tận dụng linter/type-checker/test/CI cho việc máy kiểm được; dồn token AI vào kiến trúc, logic và phản biện.

---

## I. POLICY (PHANH CẤM TUYỆT ĐỐI)

1. **Cấm sửa hoặc commit trực tiếp trên `main` / `master`.** Mọi thay đổi phải nằm trên nhánh Git hoặc worktree cô lập; chỉ merge khi người dùng duyệt.
2. **Cấm xóa dữ liệu, database, migration đã phát hành, hoặc sửa file ngoài phạm vi repo/thư mục được giao.**
3. **Cấm hardcode, log, in `Debug`, hoặc commit secret dạng plaintext** (API key, Bearer token, HMAC secret, mật khẩu). Mọi credential phải đi qua Secret Store / biến môi trường mã hóa và chỉ lưu `secret_ref`.
4. **Cấm tự bỏ qua, xóa, hoặc làm yếu test/lint/quality gate** để làm báo cáo "xanh giả". Không tự kết luận hoàn tất khi chưa chạy kiểm chứng thực tế.
5. **Cấm tách repo giữa chừng cho dự án đang triển khai** nếu chưa có ADR/quyết định chốt rõ từ người dùng.
6. **Cấm dùng chính agent vừa viết code để tự review cuối cùng** cho thay đổi lớn; phải tách phiên/subagent độc lập chỉ đọc diff + chuẩn kỹ thuật.

---

## II. RULES (LUẬT BẮT BUỘC THEO VÒNG ĐỜI)

### 0. Tư duy nền 5 lớp
1. **Codebase:** Giữ kiến trúc rõ, module ngắn gọn để cả người và AI sửa đúng chỗ.
2. **Static Analysis:** Giao cú pháp, format, type, lint cho công cụ tự động (formatter, linter, type-checker, CI).
3. **Verification:** Code chạy được khác với code đúng; bắt buộc có bằng chứng test hành vi và log chạy thật.
4. **Prose -> Machine Gate:** Luật nào máy kiểm được thì mã hóa thành lint rule hoặc script gate để CI chặn, không chỉ ghi trong `.md`.
5. **Human Review:** Người dùng giữ quyền quyết định cuối cùng; AI không tự dẫn dắt hướng đi khi chưa chốt.

### 1. Hai sổ tri thức (duy trì xuyên suốt dự án)
- **Sổ 1 (`docs/DECISIONS.md` — Bất biến):** Ghi rõ luật đặc thù dự án: giới hạn **`<= 500` dòng/file** (vượt ngưỡng phải tách module), không sửa trên `main`/`master`, DRY (tái sử dụng thay vì viết lại), chuẩn đặt tên, chuẩn bảo mật, hợp đồng API/IPC.
- **Sổ 2 (`docs/WORKLOG.md` — Cập nhật liên tục):** Ghi rõ đang làm gì, đã xong đến commit nào, còn dở việc gì, và sơ đồ kết nối module/file để bất kỳ phiên AI nào vào sau cũng làm tiếp được ngay không cần dạy lại.

### 2. Phản biện trước khi code (`Define`)
- Trước mọi tính năng mới hoặc thay đổi kiến trúc, bắt buộc tự đặt câu hỏi và trình bày: **"Ngoài cách này còn phương án nào tốt hơn / đơn giản hơn không?"** (nêu trade-off ngắn gọn).
- Nếu thấy yêu cầu còn mơ hồ, mâu thuẫn hoặc có rủi ro, phải phân tích lại và làm rõ trước khi chạm code.

### 3. Lập kế hoạch kỹ trước khi code hoặc spawn agent (`Plan`)
Với mọi tác vụ nhiều bước, chốt đủ **3 phần** trước khi triển khai:
1. **Concepts (Bất biến nghiệp vụ):** Điều gì phải luôn đúng? Xử lý trùng lặp (idempotency), lỗi một phần, chữ ký/xác thực, điều kiện biên ra sao?
2. **System (Quyền sở hữu & Luồng dữ liệu):** Module nào sở hữu trạng thái nào? Dữ liệu/sự kiện đi đường nào? Ranh giới transaction ở đâu?
3. **Nghiệm thu (Acceptance & Test Plan):** Liệt kê rõ các kịch bản E2E và Integration test (happy path, thất bại, gửi trùng, dữ liệu lỗi, crash recovery).
- Chỉ spawn worker song song cho các phần việc độc lập không chung file/state; việc phụ thuộc chạy tuần tự.

### 4. Quy trình code & Kiểm soát phạm vi (`Build`)
- **TDD tối thiểu:** Ưu tiên viết test tái hiện/xác minh hành vi trước hoặc song song với triển khai tối thiểu để test xanh.
- **Tách ranh giới rõ ràng:**
  - Dự án mới: ưu tiên tách 3 ranh giới/repo độc lập (`<ten>-frontend`, `<ten>-backend`, `<ten>-infra`), mỗi vùng có file hướng dẫn riêng (`AGENTS.md` / `CLAUDE.md`) cấm viết chéo lớp; trong frontend tách tiếp `user/`, `admin/`, `landing/`.
  - Dự án hiện hữu dạng Modular Monolith: giữ 1 repo nhưng khóa ranh giới bằng `AGENTS.md` theo từng vùng (`crates/`, `src-tauri/`, `src/`).
- **Kiểm tra cây Git sau mỗi đợt sửa:** Chạy `git status --short` / `git diff --stat` ngay sau mỗi bước để đảm bảo không sửa lạc thư mục/repo.
- **Feature Gating:** Tính năng mới rủi ro cao phải đặt sau feature flag/config gate để tắt là rollback ngay mà không ảnh hưởng luồng cũ.

### 5. Kiến trúc hệ thống (5 nhóm Pattern chuẩn)
1. **Hexagonal / Ports & Adapters:** Tách Core nghiệp vụ thuần khỏi DB, HTTP, OS, SDK bên ngoài qua interface/trait (Port). Đổi hạ tầng chỉ thay Adapter, không sửa Core.
2. **Modular Monolith mặc định:** Giữ 1 tiến trình chia module rõ ràng, gọi nhau qua hàm/trait và dùng chung transaction. Chỉ tách Microservices khi có lý do scale/tổ chức thực sự.
3. **Cửa trước & Giao tiếp:** Xác thực, rate-limit, log, đo traffic tại lớp biên. Cần kết quả tức thời dùng Call; việc hậu xử lý/tích hợp dùng Event (chấp nhận eventual consistency và giao trùng).
4. **Tin nhắn đáng tin cậy:** Dùng **Transactional Outbox** cho sự kiện quan trọng, **Idempotency Key** chống xử lý trùng, giới hạn retry có backoff và **Dead Letter / Failed Queue** có cảnh báo và cơ chế replay (không im lặng nuốt lỗi).
5. **Chống sập dây chuyền & Quan sát được:** Mọi cuộc gọi ra ngoài bắt buộc có **Timeout** rõ ràng; chỉ **Retry** khi idempotent với exponential backoff + jitter (tối đa 1 tầng retry); áp dụng **Circuit Breaker**, **Bulkhead** (bounded channels/pools), **Graceful Degradation**, và gắn **Correlation ID** / log / metrics cho mọi luồng quan trọng.

### 6. Quality Gates bắt buộc trước khi commit / báo xong (`Verify`)
Chạy script gate tự động của dự án (ví dụ `scripts/quality-gates.ps1`) và đảm bảo **PASS 100%** các cổng hiện hữu:
1. **Cấu trúc & Contract:** File đúng vị trí, `<= 500` dòng/file, contract BE-FE khớp (`0` drift).
2. **Format:** Formatter báo sạch (`cargo fmt --check`, Prettier...).
3. **Database / Migration:** Migration an toàn, không lệch schema, bật khóa ngoại/ràng buộc toàn vẹn.
4. **Secrets & Security:** Quét không có secret plaintext, không lỗi injection/path traversal.
5. **Wiring & Build:** Build sạch đầy đủ như môi trường CI (kể cả release nếu có).
6. **Strict Types & Lint:** Type-check nghiêm ngặt (`tsc --noEmit`) và linter 0 cảnh báo (`clippy -D warnings`, ESLint...).
7. **Tests:** Toàn bộ unit test và integration/E2E test pass; không có test giả chỉ để kéo coverage.
8. **Dependency Audit / License:** Không lỗ hổng nghiêm trọng và không vi phạm license.

### 7. Review theo Blast Radius & Agentic Validation (`Review` -> `Ship`)
- **Phân loại Blast Radius khi review:**
  - **Trunk Code** (core, state machine, infra, concurrency/locks, bảo mật, entry point): đọc kỹ từng dòng, phân tích side effect, error path, leak tài nguyên.
  - **Leaf Code** (component cô lập, endpoint/view mới chưa nối luồng chính): kiểm tra contract, test và Feature Gate.
- **Bằng chứng bắt buộc (Agentic Validation):** Mọi báo cáo hoàn tất/PR phải ngắn gọn và đính kèm bằng chứng thực thi thật (lệnh đã chạy, số test pass, diff contract, log/screenshot nếu có UI, mức độ rủi ro).
- **Adversarial Review Agent:** Trước khi đề xuất merge thay đổi lớn, chạy một subagent read-only độc lập (không chung ngữ cảnh chat) để phản biện diff theo `docs/DECISIONS.md` và Blast Radius; nếu phát hiện lỗi thật thì vá bằng test và chạy lại toàn bộ Quality Gates.
- **80/20 (Merge-Ready != Launch-Ready):** Test xanh và merge chỉ là 80%; 20% cuối là kiểm tra hiệu năng, bảo mật, edge case, đúng spec và mở dần an toàn trước khi phát hành thật.

---

## III. TỔ CHỨC NGỮ CẢNH & TỐI ƯU TOKEN
- **Rules vs Skills vs Commands:**
  - **Rules:** Luật nền ngắn gọn áp dụng tự động (file này, `AGENTS.md`, `CLAUDE.md`).
  - **Skills:** Quy trình chuyên sâu tải theo nhu cầu khi đúng việc để tiết kiệm context.
  - **Commands:** Lệnh tắt người dùng chủ động gõ.
- **Phong cách báo cáo:** Ngắn gọn, đi thẳng vào kết quả, rủi ro và quyết định cần người dùng chọn; không viết mô tả dài hơn diff; không bịa tiến độ hay bằng chứng.
