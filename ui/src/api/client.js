const API_BASE = "/api/v1";

export async function apiRequest(path, options = {}) {
  const method = (options.method || "GET").toUpperCase();
  const headers = { ...(options.headers || {}) };
  if (["POST", "PUT", "PATCH", "DELETE"].includes(method)) {
    headers["X-Flamingoo-CSRF"] = "1";
  }
  let body = options.body;
  if (body !== undefined && typeof body !== "string" && !(body instanceof FormData)) {
    headers["Content-Type"] = "application/json";
    body = JSON.stringify(body);
  }
  const resp = await fetch(`${API_BASE}${path}`, {
    ...options,
    method,
    headers,
    body,
    credentials: "include"
  });
  if (resp.status === 204) {
    return null;
  }
  const text = await resp.text();
  const data = text ? JSON.parse(text) : null;
  if (!resp.ok) {
    const msg = data?.error?.message || `HTTP ${resp.status}`;
    const err = new Error(msg);
    err.status = resp.status;
    err.code = data?.error?.code;
    throw err;
  }
  return data;
}

export function openEventStream(path, handlers = {}) {
  const es = new EventSource(`${API_BASE}${path}`, { withCredentials: true });
  for (const [event, fn] of Object.entries(handlers)) {
    es.addEventListener(event, (ev) => {
      try {
        fn(JSON.parse(ev.data), ev.lastEventId);
      } catch {
        fn(ev.data, ev.lastEventId);
      }
    });
  }
  return es;
}
