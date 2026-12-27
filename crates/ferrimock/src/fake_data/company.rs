//! Company and job-related generators

use super::rng::rng;
use fake::Fake;
use fake::faker::company::en::*;
use fake::faker::job::en::*;

/// Generate a random company name
pub fn fake_company() -> String {
    CompanyName().fake_with_rng(&mut rng())
}

/// Generate a random company suffix (Inc., LLC, etc.)
pub fn fake_company_suffix() -> String {
    CompanySuffix().fake_with_rng(&mut rng())
}

/// Generate a random profession/job title
pub fn fake_job_title() -> String {
    let profession: String = Profession().fake_with_rng(&mut rng());
    let words = profession.split(' ').map(|word| {
        let mut chars = word.chars();
        let first = chars.next().map(|first| first.to_uppercase().to_string());
        format!("{}{}", first.unwrap_or_default(), chars.as_str())
    });
    words.collect::<Vec<_>>().join(" ")
}

/// Generate a random industry name
pub fn fake_industry() -> String {
    Industry().fake_with_rng(&mut rng())
}

/// Generate a random job field (Engineering, Marketing, etc.)
pub fn fake_job_field() -> String {
    Field().fake_with_rng(&mut rng())
}

/// Generate a random job position (Manager, Director, etc.)
pub fn fake_job_position() -> String {
    Position().fake_with_rng(&mut rng())
}

/// Generate a random job seniority (Junior, Senior, Lead, etc.)
pub fn fake_job_seniority() -> String {
    Seniority().fake_with_rng(&mut rng())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_company() {
        let company = fake_company();
        assert!(!company.is_empty());
    }

    #[test]
    fn test_fake_company_suffix() {
        let suffix = fake_company_suffix();
        assert!(!suffix.is_empty());
    }

    #[test]
    fn test_fake_job_title() {
        let title = fake_job_title();
        assert!(!title.is_empty());
    }

    #[test]
    fn test_fake_industry() {
        let industry = fake_industry();
        assert!(!industry.is_empty());
    }
}
