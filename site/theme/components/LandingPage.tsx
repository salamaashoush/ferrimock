import { BenchmarkComparisonSection } from './BenchmarkComparisonSection';
import { EcosystemSection } from './EcosystemSection';
import { FactsStrip } from './FactsStrip';
import { FilesSection } from './FilesSection';
import { FinalCtaFooter } from './FinalCtaFooter';
import { FormalVerificationSection } from './FormalVerificationSection';
import { HeroSection } from './HeroSection';
import { LearnSection } from './LearnSection';
import { ProtocolsShowcaseSection } from './ProtocolsShowcaseSection';

export function LandingPage() {
  return (
    <main className="fm-landing">
      <HeroSection />
      <FactsStrip />
      <LearnSection />
      <FormalVerificationSection />
      <FilesSection />
      <ProtocolsShowcaseSection />
      <EcosystemSection />
      <BenchmarkComparisonSection />
      <FinalCtaFooter />
    </main>
  );
}
