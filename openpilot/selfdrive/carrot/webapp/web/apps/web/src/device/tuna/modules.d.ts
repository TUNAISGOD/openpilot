declare module 'virtual:tuna-strings' {
  export const texts: Record<'ko' | 'en' | 'zh', Record<string, string>>;
}

declare module '@tuna/features/tools/egpu_model.js' {
  export const CarrotEgpuModel: { init(): void; refresh(): Promise<void>; render(): void };
}

declare module '@tuna/features/tools/pull_progress.js' {
  export type PullView = { finished: boolean; canRetry: boolean };
  export function pullView(job: unknown, language: string): PullView;
  export function pullMarkup(): string;
  export function paintPull(root: HTMLElement, view: PullView): void;
}
