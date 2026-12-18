import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// Renovate supplies its own generated pull request description.
export const exemptAuthors = Object.freeze(['renovate[bot]']);

const templatePath = '.github/pull_request_template.md';
const templateUrl = new URL('../../' + templatePath, import.meta.url);

function sections(markdown) {
  const found = [];
  let section;
  let fence;
  // GitHub hides an unterminated comment through the end of the description.
  const lines = markdown.replace(/<!--[\s\S]*?(?:-->|$)/gu, '').split(/\r?\n/u);
  for (const line of lines) {
    // A heading inside a fenced code block is an example, not a section.
    const marker = /^ {0,3}(`{3,}|~{3,})/u.exec(line)?.[1];
    if (fence ? marker?.startsWith(fence) : marker) {
      fence = fence ? undefined : marker;
      if (section) section.filled = true;
    } else if (fence) {
      if (section && line.trim()) section.filled = true;
    } else if (line.startsWith('## ')) {
      section = { heading: line.slice(3).trim(), filled: false };
      found.push(section);
    } else if (section && line.trim()) {
      section.filled = true;
    }
  }
  return found;
}

export function descriptionProblems(body, template, author) {
  if (exemptAuthors.includes(author)) return [];
  const filled = new Set(sections(body ?? '').filter(section => section.filled)
    .map(section => section.heading.toLowerCase()));
  return sections(template).filter(section => !filled.has(section.heading.toLowerCase()))
    .map(({ heading }) => 'Add content under a "## ' + heading + '" heading. See ' + templatePath + '.');
}

function annotation(message) {
  return '::error::' + message.replaceAll('%', '%25').replaceAll('\r', '%0D').replaceAll('\n', '%0A');
}

function main(args, env) {
  let body, author;
  try {
    if (args.length === 1) {
      body = readFileSync(args[0] === '-' ? 0 : args[0], 'utf8');
    } else if (!args.length && env.GITHUB_EVENT_PATH) {
      const { pull_request: pr } = JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
      if (!pr || !(pr.body === null || typeof pr.body === 'string') || typeof pr.user?.login !== 'string') {
        throw new Error('Expected a pull_request body and author login in GITHUB_EVENT_PATH.');
      }
      body = pr.body;
      author = pr.user.login;
    } else {
      console.error('Usage: node tools/ci/pr-description.mjs <body-file|->');
      return 2;
    }

    const problems = descriptionProblems(body, readFileSync(templateUrl, 'utf8'), author);
    for (const problem of problems) {
      console.error(problem);
      if (env.GITHUB_ACTIONS === 'true') console.log(annotation(problem));
    }
    if (!problems.length) {
      console.log(exemptAuthors.includes(author)
        ? 'PR description check passed (Renovate is exempt).'
        : 'PR description check passed.');
    }
    return problems.length ? 1 : 0;
  } catch (error) {
    console.error(error.message);
    return 2;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2), process.env);
}
