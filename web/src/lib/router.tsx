import { useEffect, useState, type AnchorHTMLAttributes } from "react";

/** Tiny hash router: `#/work` → "/work". Hash keeps the axum SPA fallback irrelevant. */
const read = () => (window.location.hash.replace(/^#/, "") || "/").split("?")[0];

export function useRoute(): string {
  const [r, setR] = useState(read);
  useEffect(() => {
    const on = () => setR(read());
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);
  return r;
}

export const navigate = (to: string) => {
  window.location.hash = to;
};

export function Link({ to, ...rest }: AnchorHTMLAttributes<HTMLAnchorElement> & { to: string }) {
  return <a href={`#${to}`} {...rest} />;
}
