import { httpResource } from '@angular/common/http';
import { computed, Injectable } from '@angular/core';
import type { AuthSession } from '@semver-sage/types';

/** Who is signed in with their Synapse account: asked once for the whole page. */
@Injectable({ providedIn: 'root' })
export class AuthSessionStore {
  private readonly resource = httpResource<AuthSession>(() => '/api/auth/session');

  /** Null while unknown or when the API cannot say (value() throws on error). */
  readonly session = computed(() => (this.resource.hasValue() ? this.resource.value() : null));

  reload(): void {
    this.resource.reload();
  }
}
