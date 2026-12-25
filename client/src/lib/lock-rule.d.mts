export declare function createLockRule(backend: {
  get: () => Promise<boolean>;
  set: (required: boolean) => Promise<void>;
}): {
  required: () => boolean | undefined;
  error: () => string | undefined;
  saving: () => boolean;
  unconfirmed: () => boolean;
  refresh: () => Promise<void>;
  change: (on: boolean) => Promise<void>;
  settled: () => Promise<void>;
};
