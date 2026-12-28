import { BehaviourSection } from './BehaviourSection';
import { BenchmarkComparisonSection } from './BenchmarkComparisonSection';
import { EcosystemSection } from './EcosystemSection';
import { FactsStrip } from './FactsStrip';
import { FinalCtaFooter } from './FinalCtaFooter';
import { FormalVerificationSection } from './FormalVerificationSection';
import { HeroSection } from './HeroSection';
import { ProtocolsShowcaseSection } from './ProtocolsShowcaseSection';
import { ProveSection } from './ProveSection';
import { SourcesSection } from './SourcesSection';

export function LandingPage() {
  return (
    <main className="fm-landing">
      <HeroSection />
      <FactsStrip />
      <SourcesSection />
      <ProtocolsShowcaseSection />
      <BehaviourSection />
      <ProveSection />
      <FormalVerificationSection />
      <EcosystemSection />
      <BenchmarkComparisonSection />
      <FinalCtaFooter />
    </main>
  );
}
