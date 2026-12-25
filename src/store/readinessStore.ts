import { create } from "zustand";
import { getChatReadiness, type ChatReadiness } from "@/lib/tauri";

type Status = "ready" | "checking" | "unavailable";

interface ReadinessState {
  status: Status;
  info: ChatReadiness | null;
  /** Short reason shown when the provider cannot take a message. */
  message: string;
  poll: () => Promise<void>;
  startPolling: () => () => void;
}

const FALLBACK = "The AI provider is not ready. Check Settings.";

/** Readiness of whichever chat provider is selected, not only Ollama. */
export const useReadinessStore = create<ReadinessState>((set, get) => ({
  status: "checking",
  info: null,
  message: "Checking your AI provider…",

  poll: async () => {
    try {
      const info = await getChatReadiness();
      set({ info, status: info.ready ? "ready" : "unavailable", message: info.ready ? "" : info.message ?? FALLBACK });
    } catch (error) {
      set({ status: "unavailable", message: String(error) || FALLBACK });
    }
  },

  startPolling: () => {
    void get().poll();
    const id = setInterval(() => void get().poll(), 5000);
    return () => clearInterval(id);
  },
}));
