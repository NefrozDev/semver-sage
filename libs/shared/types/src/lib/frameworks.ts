export const FRAMEWORK_IDS = [
  'angular',
  'react',
  'vue',
  'node',
  'express',
  'nestjs',
  'nextjs',
  'nuxt',
  'svelte',
  'typescript',
] as const;

export type Framework = (typeof FRAMEWORK_IDS)[number];

export interface FrameworkInfo {
  id: Framework;
  label: string;
  /** npm packages whose installed version is the framework version. */
  packages: string[];
}

export const FRAMEWORKS: Record<Framework, FrameworkInfo> = {
  angular: {
    id: 'angular',
    label: 'Angular',
    packages: ['@angular/core'],
  },
  react: {
    id: 'react',
    label: 'React',
    packages: ['react'],
  },
  vue: {
    id: 'vue',
    label: 'Vue',
    packages: ['vue'],
  },
  node: {
    id: 'node',
    label: 'Node.js',
    packages: [],
  },
  express: {
    id: 'express',
    label: 'Express',
    packages: ['express'],
  },
  nestjs: {
    id: 'nestjs',
    label: 'NestJS',
    packages: ['@nestjs/core'],
  },
  nextjs: {
    id: 'nextjs',
    label: 'Next.js',
    packages: ['next'],
  },
  nuxt: {
    id: 'nuxt',
    label: 'Nuxt',
    packages: ['nuxt'],
  },
  svelte: {
    id: 'svelte',
    label: 'Svelte',
    packages: ['svelte'],
  },
  typescript: {
    id: 'typescript',
    label: 'TypeScript',
    packages: ['typescript'],
  },
};
