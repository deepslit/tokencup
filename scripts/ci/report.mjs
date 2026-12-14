// Last step of a job: names the failed steps in the job summary, with the end of their logs.
import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { stepReport } from './checks.mjs';

const report = stepReport(JSON.parse(process.env.STEPS || '{}'), id => {
  const file = `diagnostics/${id}.log`;
  return existsSync(file) ? readFileSync(file, 'utf8') : '';
});
console.log(report);
if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, report + '\n');
