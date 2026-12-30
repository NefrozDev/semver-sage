import { FRAMEWORKS, FRAMEWORK_IDS, Framework } from './frameworks';
import { minVersionFromRange, parseVersion } from './version';

/** Angular 1.x, i.e. AngularJS: a different framework, not an older Angular. */
export const isAngularJsVersion = (version: string | null | undefined) => {
  const major = version ? parseVersion(version)?.major : undefined;
  return major !== undefined && major < 2;
};

export interface DetectedDependency {
  framework: Framework;
  version: string;
  /** Where it was found, e.g. "dependencies.vue" or "engines.node". */
  from: string;
}

type PackageJsonLike = Partial<
  Record<'dependencies' | 'devDependencies' | 'peerDependencies', Record<string, string>>
> & { engines?: Record<string, string> };

/** Reads a package.json and returns the framework versions it pins. */
export function detectFromPackageJson(pkg: PackageJsonLike): DetectedDependency[] {
  const found: DetectedDependency[] = [];
  const sections = ['dependencies', 'devDependencies', 'peerDependencies'] as const;
  for (const framework of FRAMEWORK_IDS) {
    let hit: DetectedDependency | null = null;
    for (const section of sections) {
      for (const name of FRAMEWORKS[framework].packages) {
        const range = pkg[section]?.[name];
        const version = range ? minVersionFromRange(range) : null;
        if (version && !hit) hit = { framework, version, from: `${section}.${name}` };
      }
    }
    if (hit) found.push(hit);
  }
  // The "angular" npm package is AngularJS (1.x); Angular 2+ is "@angular/core".
  if (!found.some((d) => d.framework === 'angular')) {
    for (const section of sections) {
      const version = pkg[section]?.['angular'] ? minVersionFromRange(pkg[section]['angular']) : null;
      if (version) {
        found.push({ framework: 'angular', version, from: `${section}.angular` });
        break;
      }
    }
  }
  const nodeRange = pkg.engines?.['node'];
  const nodeVersion = nodeRange ? minVersionFromRange(nodeRange) : null;
  if (nodeVersion) found.push({ framework: 'node', version: nodeVersion, from: 'engines.node' });
  return found;
}
