import { Mastra } from '@mastra/core/mastra';
import { desk } from './agents/desk';

export const mastra = new Mastra({
  agents: { desk },
});
