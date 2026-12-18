import { ArchitectureDiagram } from './ArchitectureDiagram';
import { BenchmarkComparisonSection } from './BenchmarkComparisonSection';
import { EcosystemSection } from './EcosystemSection';
import { FinalCtaFooter } from './FinalCtaFooter';
import { FormalVerificationSection } from './FormalVerificationSection';
import { HeroSection } from './HeroSection';
import { ProofStrip } from './ProofStrip';
import { ProtocolsShowcaseSection } from './ProtocolsShowcaseSection';

export function LandingPage() {
  return (
    <main className="fm-landing">
      <HeroSection />
      <ProofStrip />
      <ProtocolsShowcaseSection />
      <FormalVerificationSection />
      <BenchmarkComparisonSection />
      <ArchitectureDiagram />
      <EcosystemSection />
      <FinalCtaFooter />
    </main>
  );
}
