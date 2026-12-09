import { useEffect } from "react";
import { useSessionStore, type DesktopRoute } from "./stores/sessionStore";
import { sessionStateLabel } from "./utils/format";
import { HistoryView } from "./views/HistoryView";
import { LiveCallView } from "./views/LiveCallView";
import { PostCallView } from "./views/PostCallView";
import { PreCallView } from "./views/PreCallView";
import { SettingsView } from "./views/SettingsView";

const NAV_ITEMS: Array<{ route: DesktopRoute; label: string }> = [
  { route: "pre_call", label: "Chuẩn bị" },
  { route: "live_call", label: "Trực tiếp" },
  { route: "post_call", label: "Sau cuộc họp" },
  { route: "history", label: "Lịch sử" },
  { route: "settings", label: "Cài đặt" },
];

export function App() {
  const activeRoute = useSessionStore((s) => s.activeRoute);
  const session = useSessionStore((s) => s.session);
  const compactMode = useSessionStore((s) => s.compactMode);
  const bootstrapped = useSessionStore((s) => s.bootstrapped);
  const error = useSessionStore((s) => s.error);

  const bootstrap = useSessionStore((s) => s.bootstrap);
  const setRoute = useSessionStore((s) => s.setRoute);
  const clearError = useSessionStore((s) => s.clearError);

  useEffect(() => {
    void bootstrap();
  }, [bootstrap]);

  const hideTopChrome = compactMode && activeRoute === "live_call";

  return (
    <div className={`app-shell ${hideTopChrome ? "shell-compact" : ""}`}>
      {!hideTopChrome && (
        <nav className="topbar" aria-label="Điều hướng chính">
          <div className="brand">
            <span className="brand-mark" aria-hidden="true">
              CA
            </span>
            <div>
              <div className="brand-title">Call Agent</div>
              <div className="brand-sub">{sessionStateLabel(session?.state)}</div>
            </div>
          </div>

          <div className="nav-tabs" role="tablist">
            {NAV_ITEMS.map((item) => {
              const isLiveDot =
                item.route === "live_call" &&
                (session?.state === "recording" || session?.state === "paused");
              return (
                <button
                  key={item.route}
                  type="button"
                  role="tab"
                  aria-selected={activeRoute === item.route}
                  className={`nav-tab ${activeRoute === item.route ? "active" : ""}`}
                  onClick={() => setRoute(item.route)}
                >
                  {isLiveDot && <span className="live-dot" aria-hidden="true" />}
                  <span>{item.label}</span>
                </button>
              );
            })}
          </div>
        </nav>
      )}

      <main className="main-content">
        {session?.fallback_notice && (
          <div className="notice-banner" role="status">
            <strong>Thông báo hệ thống:</strong> {session.fallback_notice}
          </div>
        )}

        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={clearError}
            >
              Đóng
            </button>
          </div>
        )}

        {!bootstrapped ? (
          <section className="card">
            <p className="muted-text">Đang khởi tạo SQLite, âm thanh và cài đặt...</p>
          </section>
        ) : activeRoute === "live_call" ? (
          <LiveCallView />
        ) : activeRoute === "post_call" ? (
          <PostCallView />
        ) : activeRoute === "history" ? (
          <HistoryView />
        ) : activeRoute === "settings" ? (
          <SettingsView />
        ) : (
          <PreCallView />
        )}
      </main>
    </div>
  );
}

export default App;
