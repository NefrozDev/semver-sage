import { ChangeDetectionStrategy, Component, computed, inject } from '@angular/core';
import { AuthSessionStore } from '../auth-session.store';

/** The production terms: linked until the API says which identity service it signs in with. */
export const SYNAPSE_TERMS_URL = 'https://auth.synapseengineering.dev/terms';

/**
 * The terms of use and privacy policy shared by every Synapse Engineering app, Semver Sage's
 * included. Shown even while the API is down, so they are always one click away.
 */
@Component({
  selector: 'app-terms-link',
  changeDetection: ChangeDetectionStrategy.OnPush,
  templateUrl: './terms-link.html',
  styleUrl: './terms-link.scss',
})
export class TermsLink {
  private readonly auth = inject(AuthSessionStore);

  /** They sit next to the Synapse account page: https://auth.example/account → /terms. */
  protected readonly href = computed(() => {
    const accountUrl = this.auth.session()?.accountUrl;
    return accountUrl && URL.canParse(accountUrl) ? new URL('/terms', accountUrl).href : SYNAPSE_TERMS_URL;
  });
}
