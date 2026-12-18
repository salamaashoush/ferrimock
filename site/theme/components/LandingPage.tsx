import { BenchmarkComparisonSection } from './BenchmarkComparisonSection';
import { EcosystemSection } from './EcosystemSection';
import { FinalCtaFooter } from './FinalCtaFooter';
import { FormalVerificationSection } from './FormalVerificationSection';
import { HeroSection } from './HeroSection';
import { ProtocolsShowcaseSection } from './ProtocolsShowcaseSection';

export function LandingPage() {
  return (
    <main className="fm-landing">
      <HeroSection />
      <EcosystemSection />
      <FormalVerificationSection />
      <ProtocolsShowcaseSection />
      <BenchmarkComparisonSection />
      <FinalCtaFooter />
    </main>
  );
}
