/** A browser has no `node:http` whose requests could be intercepted. */
export class ClientRequestInterceptor {
  on(): void {}
  apply(): void {}
  dispose(): void {}
}
