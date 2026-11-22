import { provideHttpClient } from '@angular/common/http';
import { HttpTestingController, provideHttpClientTesting } from '@angular/common/http/testing';
import { TestBed } from '@angular/core/testing';
import type { AuthSession } from '@semver-sage/types';
import { SYNAPSE_TERMS_URL, TermsLink } from './terms-link';

describe('TermsLink', () => {
  let http: HttpTestingController;

  function render() {
    TestBed.configureTestingModule({
      imports: [TermsLink],
      providers: [provideHttpClient(), provideHttpClientTesting()],
    });
    http = TestBed.inject(HttpTestingController);
    const fixture = TestBed.createComponent(TermsLink);
    TestBed.tick();
    const link = () => (fixture.nativeElement as HTMLElement).querySelector('a') as HTMLAnchorElement;
    return { fixture, link };
  }

  afterEach(() => http.verify());

  it('links the terms next to the Synapse account page, in a new tab', async () => {
    const { fixture, link } = render();
    http
      .expectOne('/api/auth/session')
      .flush({ username: null, accountUrl: 'http://localhost:4300/account' } satisfies AuthSession);
    await fixture.whenStable();

    expect(link().href).toBe('http://localhost:4300/terms');
    expect(link().textContent?.trim()).toBe('Terms of use and privacy');
    expect(link().target).toBe('_blank');
    expect(link().rel).toBe('noopener');
  });

  it('links the production terms until the API has answered', () => {
    const { link } = render();

    expect(link().href).toBe(SYNAPSE_TERMS_URL);
    expect(SYNAPSE_TERMS_URL).toBe('https://auth.synapseengineering.dev/terms');
    http.expectOne('/api/auth/session');
  });

  it('still links the production terms when the API is down', async () => {
    const { fixture, link } = render();
    http.expectOne('/api/auth/session').flush('down', { status: 502, statusText: 'Bad Gateway' });
    await fixture.whenStable();

    expect(link().href).toBe(SYNAPSE_TERMS_URL);
  });

  it('ignores an account address it cannot read', async () => {
    const { fixture, link } = render();
    http.expectOne('/api/auth/session').flush({ username: null, accountUrl: 'not a url' } satisfies AuthSession);
    await fixture.whenStable();

    expect(link().href).toBe(SYNAPSE_TERMS_URL);
  });
});
