export declare function lockRule(
  saved: {
    get: () => Promise<boolean>;
    set: (required: boolean) => Promise<void>;
  },
  show: (required: boolean) => void
): {
  refresh: () => Promise<void>;
  change: (required: boolean) => Promise<boolean>;
};
