-- labels table exactly as hub-core state.rs creates it; the plugin reads it read-only
CREATE TABLE labels (
  project TEXT NOT NULL,
  key TEXT NOT NULL,
  ai_title TEXT,
  ai_summary TEXT,
  ai_head TEXT,
  ai_model TEXT,
  ai_ms INTEGER,
  ai_at INTEGER,
  ai_error TEXT,
  title TEXT,
  summary TEXT,
  PRIMARY KEY (project, key)
);
INSERT INTO labels (project, key, ai_title, ai_summary, title, summary)
  VALUES ('demo', 'feat/golden-path', 'Ruta dorada', 'Resumen de IA: ignorado, hay uno manual.', NULL, 'Resumen manual del cambio, con acentos y «comillas».');
INSERT INTO labels (project, key, ai_title, ai_summary)
  VALUES ('demo', 'other', 'Otra rama', 'No debe aparecer.');
