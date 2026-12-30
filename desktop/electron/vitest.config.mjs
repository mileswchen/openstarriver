import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    environment: 'jsdom',
    globals: true,
    include: ['renderer/**/*.test.{ts,tsx}', 'engineProxy.test.ts', 'engineLifecycle.test.ts'],
    setupFiles: [],
  },
});
