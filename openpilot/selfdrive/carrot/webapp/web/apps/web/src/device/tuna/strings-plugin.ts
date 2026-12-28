import { readFileSync } from 'node:fs';
import type { Plugin } from 'vite';

const id = 'virtual:tuna-strings';
/** Only what the borrowed screens show. The files hold every text of the old page. */
const wanted = /^(?:model_library_|egpu_model_|upload_|log_upload|recent_log|no_completed_logs)/;

type Strings = Record<string, string>;

/** The texts of the page on port 7000, so both pages keep saying the same. */
export function tunaStrings(folder: string): Plugin {
  function read(language: string) {
    const path = folder + language + '.js';
    let strings: Strings = {};
    const register = (name: string, content: { strings?: Strings }) => {
      if (name === language) strings = content.strings ?? {};
    };
    // These files are part of this checkout and call this one function.
    new Function('window', readFileSync(path, 'utf8'))({ CarrotTranslations: { register } });
    return { path, strings: Object.fromEntries(Object.entries(strings).filter(([key]) => wanted.test(key))) };
  }
  return {
    name: 'carrot-tuna-strings',
    resolveId: name => name === id ? '\0' + id : undefined,
    load(name) {
      if (name !== '\0' + id) return;
      const texts = Object.fromEntries(['ko', 'en', 'zh'].map(language => {
        const { path, strings } = read(language);
        this.addWatchFile(path);
        return [language, strings];
      }));
      return 'export const texts = ' + JSON.stringify(texts) + ';';
    },
  };
}
