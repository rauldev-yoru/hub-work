import { clsx, type ClassValue } from "clsx";
export const cn = (...v: ClassValue[]) => clsx(v);
export const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));
