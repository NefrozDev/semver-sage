import { detectFromPackageJson, isAngularJsVersion } from './detect';

describe('isAngularJsVersion', () => {
  it.each(['1', '1.x', '1.8.3', 'v1'])('says %s is AngularJS', (version) => {
    expect(isAngularJsVersion(version)).toBe(true);
  });

  it.each(['2', '17.1', 'latest', '', null, undefined])('says %s is not', (version) => {
    expect(isAngularJsVersion(version)).toBe(false);
  });
});

describe('detectFromPackageJson', () => {
  it('reads dependency ranges and engines', () => {
    const found = detectFromPackageJson({
      dependencies: { vue: '^2.6.14', express: '~4.18.2' },
      devDependencies: { '@angular/core': '>=12.0.0 <13' },
      engines: { node: '>=18' },
    });
    expect(found).toEqual([
      { framework: 'angular', version: '12.0.0', from: 'devDependencies.@angular/core' },
      { framework: 'vue', version: '2.6.14', from: 'dependencies.vue' },
      { framework: 'express', version: '4.18.2', from: 'dependencies.express' },
      { framework: 'node', version: '18', from: 'engines.node' },
    ]);
  });

  it('skips ranges without a concrete version', () => {
    expect(detectFromPackageJson({ dependencies: { react: 'latest' } })).toEqual([]);
  });
});
